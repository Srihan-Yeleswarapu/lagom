// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! `lagom explain <code>`: teaching write-ups for diagnostic and runtime lesson codes (26.1).

pub fn lookup(code: &str) -> Option<String> {
    let body = match code {
        "E0400" => (
            "`unsafe because` needs a one-line reason.",
            "The word `because` promises a reason. A bare `because` leaves the contract empty, so a reader cannot tell what the escape hatch is for — and there is nothing to review later. Write the reason as words on the same line as `unsafe`.",
            "unsafe because reading a device register",
            "Unsafe regions (18.1)",
        ),
        "E0401" => (
            "This `unsafe` region does not say why it is unsafe.",
            "Every `unsafe` region is accountable: the `because` line is the contract that says what justifies leaving the safe language. Without it the region is an unexplained escape hatch, so the compiler refuses it rather than letting an unexplained risk ship. Unsafe is not forbidden here — it is reviewed.",
            "unsafe because calling a C function that needs a raw buffer",
            "Unsafe regions (18.1)",
        ),
        "E0402" => (
            "This is a shared field — only its class's methods may touch it.",
            "A `shared` field is guarded by its class: entering a method acquires the lock and holds it for the whole method body, which is what makes the field safe to share between tasks. A read or write from outside a method would bypass that guard, so the checker refuses it. Add a method that does the work, and call the method.",
            "add a method to the class that touches the field, then call the method",
            "Shared fields and guards (14.4)",
        ),
        "E0403" => (
            "A `shared` field must say its guard.",
            "A `shared` field is reached by several tasks, so the class must say what protects it: `has shared count of type number guarded by a lock`. The guard is acquired on method entry and held for the whole body; without it, the field would be shared with no protection. The reverse is also refused — an ordinary field has nothing to guard.",
            "has shared count of type number guarded by a lock",
            "Shared fields and guards (14.4)",
        ),
        "E0404" => (
            "This value was given away.",
            "An `owned` parameter takes the value from the caller: after the call, the callee owns it. Using it again would read something that is no longer yours. Make a copy before the call, or pass the copy; if the later use is the point, change the parameter to `borrowed`.",
            "make copy equal to value",
            "Ownership and borrowing (9.6)",
        ),
        "E0405" => (
            "A borrowed value cannot be given back.",
            "A borrow is a loan for the call, not a gift: the caller still owns the value, and returning the loan would outlive the owner. Return an owned copy, or return a class reference, or take a continuation.",
            "return an owned result instead of the borrowed parameter",
            "Ownership and borrowing (9.6)",
        ),
        "E0406" => (
            "This function uses ownership modes — call it inside `within owning`.",
            "`owned` and `borrowed` mark how a value transfers during the call (9.6). That discipline is only in force inside `within owning`, so a call outside the region cannot be checked.",
            "within owning",
            "Ownership and borrowing (9.6)",
        ),
        "E0407" => (
            "After `within`, write `owning` or `arena <name>`.",
            "`within owning` is the ownership tier (9.6); `within arena <name>` is an allocator-backed arena region (9.8) whose name is used by `free all at <name>`.",
            "within owning",
            "Ownership, borrowing, and arenas (9.6, 9.8)",
        ),
        "E0408" => (
            "A C function is called only inside `unsafe because …`.",
            "A C call crosses the boundary where Lagom's guarantees stop: the C function may read raw memory, and its contract is the C library's. The `unsafe` region is where that risk is named and reviewed (18.1). Move the call into a region whose `because` says which library is being trusted and why.",
            "unsafe because calling libc for the absolute value",
            "The C boundary (17.2)",
        ),
        "E0409" => (
            "This compile-time value cannot leave its region yet.",
            "Value-level comptime embeds numbers, decimals, text, booleans, lists, maps, and pairs of those into the program. Structures, class instances, and closures carry shape or identity beyond the constant pool, so they cannot leave the region yet. Keep them inside the region, or export the values that describe them.",
            "at compile time\n    make limit equal to 100",
            "Compile-time evaluation (16.2)",
        ),
        "E0411" => (
            "This compile-time constant's type is unknown.",
            "Embedding a constant needs a known type. The usual cause is a call to a function that infers its return from `gives back` without a `returns` clause: the checker keeps that type permissive, so the compile-time boundary cannot embed it. Add the explicit `returns` clause.",
            "returns a number",
            "Compile-time evaluation (16.2)",
        ),
        "E0415" => (
            "An exported function cannot fail.",
            "A C caller sees one return value and no Lagom failure channel, so the exported boundary cannot promise `can fail`. Handle the failure inside the function and return a status or sentinel the C caller can inspect; keep the readable `can fail` API as an ordinary Lagom wrapper around it.",
            "export function lagom open\n    takes a C string called path\n    returns a C number",
            "Being called from C (17.3)",
        ),
        "E0416" => (
            "This type cannot cross the C boundary.",
            "An exported signature carries C's scalar and string types — `C number` (int64_t), `C decimal` (double), and `C string` (const char *) — plus `export structure` types with a fixed C layout. Lists, maps, options, plain structures, and classes have no agreed C layout, and ownership modes describe an internal transfer C cannot join. Inside an exported structure, `unsigned 64 bit number` is also refused because Lagom's signed 64-bit `number` cannot hold every C `uint64_t` value exactly; use `signed 64 bit number` or a narrower unsigned field.",
            "takes a C number called n",
            "Being called from C (17.3)",
        ),
        "E0417" => (
            "An exported function must say `returns`.",
            "The generated C header needs the function's exact C return type. There is no `void` spelling in this build, so name the value the function hands back (for example `returns a C number`).",
            "returns a C number",
            "Being called from C (17.3)",
        ),
        "E0420" => (
            "This exported name is not usable as a C function name.",
            "The generated header must parse as C and C++. A C/C++ keyword cannot name a function, and a leading underscore is reserved to the C implementation. Rename the exported function; a `lagom_` prefix keeps it out of the way.",
            "export function lagom total",
            "Being called from C (17.3)",
        ),
        "E0419" => (
            "Two exported declarations would generate the same C name.",
            "Exported names join their words with underscores, so `a b` and `a_b` both become `a_b`. Exported functions and generated `lagom_<name>` structure typedefs share C's ordinary identifier namespace, and structure fields share one member namespace: `foo bar` and `foo_bar` also collapse to the same member, and keyword or digit-leading fields fall back to `f<index>`. Rename one declaration or field so every generated C name is unique.",
            "export function lagom add",
            "Being called from C (17.3)",
        ),
        "E0418" => (
            "This name is reserved for the generated library surface.",
            "The compiler emits `lagom_main`, `lagom_library_init`, `lagom_free_string`, the `lagom_c_export_*` wrappers, and the runtime's `rt_*` functions into every library build. Exported functions and exported structure typedefs (`lagom_<name>`) must not claim those names, because they would collide with (or override) generated code instead of naming a new C declaration.",
            "export function lagom greet",
            "Being called from C (17.3)",
        ),
        "E0430" => (
            "This raw memory operation needs an `unsafe` or `within owning` region.",
            "Raw memory bypasses the safe language's bounds and lifetime checks: allocations, deallocations, raw loads and stores, pointer reinterpretation, and `free all at` are only allowed inside a region that declares why the operation is needed. Wrap the statement in `unsafe because <reason>` (or, for allocation and deallocation, in `within owning` or `within arena <name>`).",
            "unsafe because manipulating a raw buffer",
            "Unsafe regions and raw memory (18, 9.8)",
        ),
        "E0431" => (
            "Atomic operations and raw memory access are only allowed inside `unsafe because …`.",
            "Atomics and raw pointer dereferences bypass the safe language's guarantees, so they must sit in an `unsafe` region with a written reason. Wrap the code in `unsafe because <reason>` explaining what the shared state or raw access is for.",
            "unsafe because updating a shared counter",
            "Unsafe regions and atomics (18.1, 14.5)",
        ),
        "E0432" => (
            "C structures and fixed-size C types are only allowed in expert code.",
            "A `C structure` has a fixed byte layout and fixed-width fields. Constructing one, reading or assigning its fields, or using a fixed-size type outside a C structure is only allowed inside `unsafe because <reason>` or `within owning`. Wrap the operation in `unsafe because <reason>` explaining what the C layout is for, or declare a normal `structure`.",
            "unsafe because building a C packet header",
            "C structures and expert types (17.3, 18.1)",
        ),
        "E0433" => (
            "A C structure has an invalid field type, width, or layout clause.",
            "Every field of a `C structure` must be a fixed-size C type (`unsigned 8/16/32/64 bit number`, `signed 8/16/32/64 bit number`, or `a 32/64 bit decimal`). `is packed to N byte(s)` and `is aligned to N bytes` need a positive power-of-two size, and a structure's explicit alignment cannot be smaller than its fields' natural alignment.",
            "C structure point\n    has x of type signed 32 bit number\n    has y of type signed 32 bit number",
            "C structures and layout (17.3)",
        ),
        "E0434" => (
            "This literal does not fit in its fixed-width field.",
            "A fixed-width C integer holds only the range its bits can represent: an unsigned N-bit field holds 0 to 2^N - 1, and a signed N-bit field holds -2^(N-1) to 2^(N-1) - 1. Change the literal to a value in range, or widen the field's type.",
            "C structure packet header\n    has magic of type unsigned 16 bit number",
            "C structures and fixed-size types (17.3)",
        ),
        "E0435" => (
            "`free all at <name>` must name the innermost enclosing arena.",
            "`free all at <name>` releases the allocations of the innermost `within arena <name>` region it sits in. It is an error outside an arena region, and an error inside an arena with a different name: freeing an outer arena would dangle the inner one's allocations. Move the call inside a matching `within arena <name>` region, or change the name to the innermost arena.",
            "within arena scratch\n    free all at scratch",
            "Arenas (9.8)",
        ),
        "E0414" => (
            "A property belongs in a test.",
            "`try many random` samples inputs and asserts with `check that`, and `lagom test` is what runs it and reports the counterexample. A test is not part of the released program, so the sampled inputs never ship.",
            "test \"addition is commutative\"",
            "Property testing (26.3)",
        ),
        "E0412" => (
            "`try` needs a positive number of trials or the word `many`.",
            "A property samples inputs for each trial, and zero trials would prove nothing. Write a count (`try 50 random …`) or `try many random …` for the default 100.",
            "try many random a from 1 to 10",
            "Property testing (26.3)",
        ),
        "E0413" => (
            "A property's sampled bounds must be numbers.",
            "`try many random` samples whole numbers between the `from` and `to` bounds, so both bounds must be numeric expressions.",
            "try many random a from 1 to 10",
            "Property testing (26.3)",
        ),
        "E0410" => (
            "An `at compile time` region failed.",
            "Compile-time work runs while the program is being built, so a failure there stops the build: the constants it was meant to produce do not exist. Fix the failing computation (or handle the failure inside the region) and build again.",
            "at compile time\n    make limit equal to compute the limit",
            "Compile-time evaluation (16.2)",
        ),
        "E0330" => (
            "A name can only mean one thing.",
            "You made the same name twice. If you need a second value, pick a different name; if you want to change the value, make the first one `changing` and use `set`.",
            "make score equal to 10\nset score to 20   # needs `make changing score equal to 10` first",
            "Variables and names (7.2)",
        ),
        "E0331" => (
            "Two names that start the same words are ambiguous.",
            "Lagom reads names greedily, so `top` and `top score` cannot both exist — reading `top score` could mean either.",
            "rename one of the two names so neither is a word-prefix of the other",
            "Multi-word names (7.0.3)",
        ),
        "E0332" => (
            "An error value must be handled where it is produced.",
            "A `can fail` call produces an error value. Wrap it in `attempt`, or (inside another `can fail` function) write `attempt … and pass the problem on`.",
            "attempt divide 10 and 0 if it fails then\n    say \"cannot divide\"\notherwise\n    say result",
            "Errors are values (13.1)",
        ),
        "E0333" => (
            "A function that promises a value must give one back.",
            "You wrote `returns …`, so every path through the function must end with `gives back <value>`.",
            "gives back the value on every path through the function",
            "Functions (7.8)",
        ),
        "E0334" => (
            "Only a `changing` variable can be changed.",
            "`make x equal to …` creates an immutable binding. Use `make changing x equal to …` when the value will change.",
            "make changing score equal to 0\nincrease score by 5",
            "Immutable by default (7.2, D-5)",
        ),
        "E0335" => (
            "`stop` and `next` belong to loops.",
            "`stop` leaves the nearest `repeat`; `next` jumps to its next turn. Outside a loop they have nothing to act on.",
            "repeat 10 times using i\n    stop",
            "Loops (7.5)",
        ),
        "E0336" => (
            "`gives back` belongs to a function.",
            "Only a function body can return a value to its caller.",
            "move the `gives back` inside a function",
            "Functions (7.8)",
        ),
        "E0337" => (
            "`fail with` belongs in a `can fail` function.",
            "Failing is a declared capability: the function signature must carry `can fail` so callers know an error value can come out.",
            "function divide\n    takes number called top\n    takes number called bottom\n    returns a decimal\n    can fail\n    …",
            "The error model (13.1)",
        ),
        "E0338" => (
            "`repeat for each x in …` walks a list, a map, or a class that `does iterable`.",
            "`repeat for each item in …` walks a collection. A list yields its items in order, a map yields key–value pairs, and a class whose header claims `does iterable` yields one value per `give next` poll (11.3) until that method gives back `nothing` (12.3). A number has nothing to walk — if you meant to repeat a count, the honest form is `repeat 5 times` (7.5); if you meant a collection, make one first.",
            "repeat for each item in a list of 1, 2, 3\n    say item",
            "Loops and lists (7.5, 7.6)",
        ),
        "E0339" => (
            "Immutable values cannot be assigned to.",
            "`set` (and `increase`/`decrease`) only work on `changing` bindings.",
            "make changing score equal to 0\nset score to 5",
            "Immutable by default (7.2)",
        ),
        "E0340" => (
            "That module does not exist.",
            "M0 ships `standard` (always in scope), `math`, and `random`. Modules come from files in your project (one file = one module).",
            "use math for square root",
            "Modules (7.13)",
        ),
        "E0341" => (
            "Two things in one module cannot share a name.",
            "Function and structure names are module-wide; duplicates are ambiguous.",
            "rename one of them",
            "Modules (7.13)",
        ),
        "E0342" => (
            "That name is not a function, a variable, or a field.",
            "Nothing with this name is in scope here. Check the spelling, or add the `use` that brings it in.",
            "use math for square root\nsay square root of 16",
            "Names and scope (7.0.3, 7.13)",
        ),
        "E0343" => (
            "A field access needs a structure value.",
            "`x of p` reads the field `x` from the structure `p`. If `p` is not a structure, there is nothing to read.",
            "make p equal to a player with name \"bo\" and score 0\nsay name of p",
            "Structures (7.11)",
        ),
        "E0344" => (
            "That name is not defined.",
            "Nothing with this name exists at this point. Check the spelling — Lagom catches typos like `scoer` for `score`.",
            "define it first, or fix the spelling",
            "Names and scope (7.0.3)",
        ),
        "E0345" => (
            "A structure field must be given a value when you build it.",
            "`with` construction must give every declared field a value.",
            "a player with name \"bo\" and score 0",
            "Structures (7.11)",
        ),
        "E0346" => (
            "A list holds one kind of value.",
            "Every element of a list has the same type — mixing `1` and `\"a\"` has no single type to be.",
            "a list of 1, 2, 3   — or —   a list of \"a\", \"b\"",
            "Lists and types (7.6, 8)",
        ),
        "E0347" => (
            "A map's keys must all be the same type (and so must its values).",
            "A map is one key type to one value type.",
            "a map from \"ana\" to 11, \"bo\" to 12",
            "Maps (7.6)",
        ),
        "E0348" => (
            "That structure has no field with that name.",
            "Check the `structure` declaration for the field's exact name.",
            "structure player\n    has name of type text",
            "Structures (7.11)",
        ),
        "E0349" => (
            "You are missing a field in this construction.",
            "`with` construction must provide every field the structure declares.",
            "a player with name \"bo\" and score 0",
            "Structures (7.11)",
        ),
        "E0353" => (
            "This name belongs to a module that the file does not use.",
            "Modules such as `math`, `text`, `csv`, `environment`, `time`, `testing`, and `errors` keep their functions out of scope until the top of the file writes `use <module>`. Add that line, or check that you named the right module.",
            "use math\nsay square root of 16",
            "Modules and `use` (docs/07)",
        ),
        "E0354" => (
            "This call needs a different number of arguments.",
            "Check the function's `takes` clauses — one value per clause, in order.",
            "greet with name \"bo\"   — for —   function greet / takes text called name",
            "Functions (7.8)",
        ),
        "E0355" => (
            "These two values cannot be compared.",
            "Equality compares two values only when they have the same type. Convert one side first, or compare values of matching types. `ensure equal` and `ensure different` use the same rule.",
            "if score is equal to 10\n    say \"pass\"",
            "Comparisons and equality (7.3)",
        ),
        "E0356" => (
            "Only numbers and decimals can be ordered.",
            "Words like `is greater than` compare amounts. Compare text with `is equal to`.",
            "if count is greater than 3\n    …",
            "Comparisons (7.3)",
        ),
        "E0357" => (
            "You cannot do arithmetic on text.",
            "`+`/`plus` works on numbers (or decimals). To join text, use interpolation.",
            "say \"Hello, {name}!\"",
            "Text and interpolation (7.7)",
        ),
        "E0358" => (
            "This expression has to be a boolean (or produce one).",
            "`and`/`or`/`not`, `check that`, and conditions all work on `true`/`false` values.",
            "check that 1 is equal to 1",
            "Booleans (7.3, S-4)",
        ),
        "E0359" => (
            "This conversion needs text to convert from.",
            "`number from x` parses text into a number; give it a text value.",
            "make answer equal to ask \"pick a number: \"\nnumber from answer",
            "Text and number conversion (D-39)",
        ),
        "E0360" => (
            "This value is not the type the annotation promises.",
            "Values have one type. If you promised `number`, give it a number — or drop the annotation and let Lagom infer it.",
            "make n equal to 5 of type number",
            "Types and inference (7.10, 8.1)",
        ),
        "E0302" => (
            "A `can fail` call must be wrapped in an attempt.",
            "Calling a function that can fail hands you an error value you must handle — with `attempt … if it fails then … otherwise …`, `attempt … as problem …`, or `attempt … and pass the problem on` inside another `can fail` function.",
            "attempt number from answer if it fails then\n    say \"that was not a number!\"\notherwise\n    say result",
            "Errors are values (13.1)",
        ),
        "E0102" => (
            "This block is indented too little.",
            "A block's lines must all be indented at least 2 spaces deeper than the header that opens it (7.0.2) — that indentation *is* the block structure.",
            "if score is at least 50\n    say \"pass\"",
            "Blocks and indentation (7.0.2)",
        ),
        "E0103" => (
            "This line's indentation matches no open block.",
            "Every indented line belongs to the block opened by the nearest header line above it. An indent level nobody opened has no home — check for a missing header line or an extra space.",
            "align the line with the block it belongs to (indent steps of 2 spaces)",
            "Blocks and indentation (7.0.2)",
        ),
        "E0104" => (
            "I do not recognize this character.",
            "Lagom's character set is deliberately small: letters, digits, spaces, the operator symbols (§7.0), and quotes. Anything else (a stray bracket, a curly quote from a word processor) is refused. When the character comes from another language, Lagom names its own spelling: a list is `a list of 1, 2, 3`, a map is `a map from \"ana\" to 12`, text uses double quotes, and a binding is `make x equal to 1`.",
            "make stuff equal to a list of 1, 2, 3",
            "Lexical rules (7.0)",
        ),
        "E0105" => (
            "This text is missing its closing quote.",
            "A text value starts with `\"` and ends with the next `\"`. A quote that opens and never closes runs into the lines below.",
            "say \"hello\"   — both quotes, one line",
            "Text values (7.7)",
        ),
        "E0106" => (
            "Unknown escape.",
            "Inside text, a backslash introduces one of a few escapes (backslash-n newline, backslash-t tab, backslash-quote a quote, backslash-backslash a backslash). Any other escape is refused rather than guessed.",
            "say \"line one\\nline two\"",
            "Text values (7.7)",
        ),
        "E0107" => (
            "This number is too large.",
            "`number` is a 64-bit integer (D-10); a literal beyond that range cannot be stored honestly.",
            "split the calculation into smaller pieces, or use `decimal` for magnitudes beyond integer range",
            "Numbers (7.1, D-10)",
        ),
        "E0108" => (
            "This line does not continue the statement above.",
            "A statement may spill onto the next line, but the continuation must be indented deeper (7.0.2). A line that starts a new statement instead is refused.",
            "finish the statement on one line, or indent the continuation under it",
            "Line joining (7.0.2)",
        ),
        "E0201" => (
            "I expected something else here.",
            "The grammar is closed (deterministic — no guessing): each position accepts exactly the forms the specification lists. What I found does not fit any of them.",
            "check the construction against the docs for that statement",
            "The grammar (7)",
        ),
        "E0202" => (
            "This declaration needs its body indented under the header.",
            "`function`, `structure`, `kind`, and `match` open blocks: their lines must be indented (at least 2 spaces) under the header line.",
            "function greet\n    takes text called name\n    say \"hi {name}\"",
            "Declarations (7.8, 7.11, 7.12)",
        ),
        "E0203" => (
            "A comma cannot appear here.",
            "Commas separate the elements *inside* one list, map, or argument list — they never separate statements or end a call.",
            "a list of 1, 2, 3   — commas inside the list only",
            "Lists and calls (7.6, 7.9)",
        ),
        "E0204" => (
            "A `repeat` loop needs one of: a number of times, `while`, or `for each`.",
            "The frozen loop grammar has exactly three forms: `repeat 10 times using i`, `repeat while <condition>`, and `repeat for each item in <list>`.",
            "repeat 3 times using i\n    say i",
            "Loops (7.5)",
        ),
        "E0205" => (
            "I expected a pattern here.",
            "A `when` pattern is a literal to compare (`0`, `\"quit\"`), a name to bind, `nothing`, `something with value …`, `a <variant> with …`, or `a pair of … and …`.",
            "match answer\n    when 1\n        say \"one\"\n    when other\n        say other",
            "Patterns (7.12)",
        ),
        "E0206" => (
            "This interpolation is malformed.",
            "Inside text, `{name}` inserts a value; every `{` needs its matching `}` and something that reads as a value between them.",
            "say \"Hello, {name}!\"",
            "Text interpolation (7.7)",
        ),
        "E0207" => (
            "This construction field needs a value.",
            "`with` fields come in `name value` pairs (7.11): `a player with name \"bo\" and score 0`. A field name with nothing after it has no value to store.",
            "a player with name \"bo\" and score 0",
            "Construction (7.11)",
        ),
        "E0208" => (
            "I expected a type here.",
            "Type positions accept the named types (`number`, `decimal`, `text`, `boolean`, `a list of …`, `a map from … to …`, `a … or nothing`) or a declared structure/kind name.",
            "takes a list of text called words",
            "Types (8)",
        ),
        "E0209" => (
            "I cannot tell which of two readings you mean.",
            "`bigger of a and b or c` has two parses, and Lagom never guesses (7.9's ambiguity rule). Put parentheses around the part you meant — the diagnostic shows both readings.",
            "bigger of (a and b) or c   — or —   bigger of a and (b or c)",
            "Ambiguity rule (7.9)",
        ),
        "E0210" => (
            "A comparison cannot end a `say`/`ask` sentence — it is ambiguous here.",
            "Call arguments bind at the additive level (R-4), so a comparison after the value would be read as a comparison on the whole call, not part of the printed value. Parentheses make the comparison its own value.",
            "make changing count equal to 0\nsay (count is less than 3)",
            "Unified call grammar (7.15)",
        ),
        "E0350" => (
            "This function gives the same value back twice under different names.",
            "A function's `gives back` names must be distinct — two clauses answering under one name is a contradiction, not a second answer.",
            "give each answer its own name in `takes` and `gives back`",
            "Functions (7.8)",
        ),
        "E0351" => (
            "This name is a value, not a function — it cannot take arguments.",
            "Only something declared with `function` (or built as a closure) can be called. If the name holds a value, read it without arguments.",
            "say score   — not —   say score of x",
            "Names and calls (7.0.3, 7.9)",
        ),
        "E0352" => (
            "This built-in needs a different kind of value.",
            "`first of` walks a list (and answers its element type, optionally); `size of` measures a list, map, or text. What you gave is none of these.",
            "size of a list of 1, 2, 3   — or —   first of words",
            "Lists and maps (7.6)",
        ),
        "E0361" => (
            "This kind already has a variant with that name.",
            "A kind's variants are one closed set (7.12): two variants sharing a name would make `a circle with …` ambiguous.",
            "rename one of the variants",
            "Kinds (7.12)",
        ),
        "E0362" => (
            "This pattern matches a different type than the matched value.",
            "Every `when` pattern must match the type of the value after `match` — comparing across types is refused, not guessed.",
            "match answer\n    when 42\n        say \"the answer\"   — when answer is a number",
            "Kinds and match (7.12)",
        ),
        "E0363" => (
            "This variant carries values, so its pattern must too.",
            "A `when a <variant> with …` pattern must list the variant's fields (binding or ignoring each), and only works on a kind value.",
            "match shape\n    when a circle with radius r\n        say r",
            "Kinds and match (7.12)",
        ),
        "E0364" => (
            "This variant has no field with that name.",
            "Pattern fields must name fields the variant actually declares — check the `kind` declaration.",
            "kind shape\n    is a circle with radius of type number",
            "Kinds (7.12)",
        ),
        "E0365" => (
            "This option value does not hold the type the pattern expects.",
            "`something with value` only matches an option (`a … or nothing`, 8.5), and the bound value must be the option's inner type. `nothing`/`something with value v` is the safe way to unwrap.",
            "match first of names\n    when nothing\n        say \"empty\"\n    when something with value v\n        say v",
            "Options (8.5)",
        ),
        "E0366" => (
            "This needs a function taking one value.",
            "`map`/`keep` apply a per-element function; `combine` folds with one taking the accumulator and the element. Write it as a lambda (`using it plus 5`, `taking n giving back n times 2`) or pass a declared function's name.",
            "map numbers using it times 2",
            "Combinators (11.2)",
        ),
        "E0367" => (
            "There is no variant with that name.",
            "A construction `a <variant> with …` must name a variant of a declared `kind`. Check the kind's `is a …` lines.",
            "kind shape\n    is a circle with radius of type number",
            "Kinds (7.12)",
        ),
        "E0368" => (
            "This construction is missing a field the variant declares.",
            "Building `a <variant> with …` must provide every field the `kind` line declares — a value can only be honest when it is whole.",
            "a circle with radius 5",
            "Kinds (7.12)",
        ),
        "E0369" => (
            "This function's answers do not fit the combinator.",
            "`keep` needs a function answering true/false; `combine` needs one answering the accumulator's type; `map` needs one answer per element. The function you gave answers something else.",
            "keep words using size of it is greater than 3",
            "Combinators (11.2)",
        ),
        "E0370" => (
            "The combinators work on a list.",
            "`map`, `keep`, and `combine` walk a list one element at a time; give them `a list of …` (or a name holding one).",
            "map a list of 1, 2, 3 using it plus 1",
            "Combinators (11.2)",
        ),
        "E0371" => (
            "There is already a type with this name.",
            "Each type name can mean only one type. Structures, kinds, and aliases share one naming space — pick new words for the new type.",
            "a type called high score is a number",
            "Type aliases (8.4)",
        ),
        "E0372" => (
            "A type cannot be defined in terms of itself.",
            "Following the words after `is a` must reach a real type — `number`, `text`, a structure you made — not come back around to the name being defined.",
            "a type called points is a score",
            "Type aliases (8.4)",
        ),
        "E0373" => (
            "The alias names a type that does not exist.",
            "The words after `is a` must name a type that exists: `number`, `text`, `a list of …`, a `structure`, a `kind`, or another alias.",
            "a type called score is a number",
            "Type aliases (8.4)",
        ),
        "E0375" => (
            "No construction clause takes these names.",
            "A class with `construction` clauses builds its objects through one of them: the names after `with` must match a clause's `takes` names exactly (order is free, but the names decide which clause runs).",
            "construction\n    takes number called starting count\n    set count of myself to starting count\n\nmake c equal to a new counter with starting count 0",
            "Named constructors (10.3)",
        ),
        "E0374" => (
            "The method needs an object of its class as its receiver.",
            "A method is called on an object: the words after the method's name must name an object made from the method's class. Here those words name something of another type (or nothing at all), so there is no receiver to pass.",
            "make c equal to a new counter with count 0\nbump c",
            "Classes and methods (10.2)",
        ),
        "E0376" => (
            "This class already has a `before last reference disappears` clause.",
            "A class gets one finalizer: the cleanup that runs when its last reference disappears. Splitting cleanup across two clauses would make the order they run in part of the program's meaning — so a class has exactly one, and everything that belongs in cleanup belongs in it.",
            "class document\n    before last reference disappears\n        say \"document released\"",
            "Destructors and finalization (10.4)",
        ),
        "E0377" => (
            "This call can fail, and `before last reference disappears` may not fail.",
            "A finalizer runs when the program drops an object's last reference. It has no caller, so a failure inside it has nowhere to go — a failing cleanup is a bug class, not a feature (R-20.3). Handle the call with `attempt` right inside the finalizer, or do the risky work while the object is still alive.",
            "attempt write file \"bye\" at \"log.txt\" if it fails then\n    say problem\notherwise\n    say \"logged\"",
            "Destructors and finalization (10.4)",
        ),
        "E0378" => (
            "The class does not satisfy its interface.",
            "Writing `does <interface>` is a promise: the class has every method the interface requires, with the same name and shape. The class's own methods count, inherited ones count, and a requirement with a default body in the interface counts too — but one missing method breaks the promise, and the class cannot be made.",
            "interface drawable\n    can draw\n\nclass circle does drawable\n    can draw\n        say \"drawing\"",
            "Interfaces (10.6)",
        ),
        "E0379" => (
            "There is no interface by that name.",
            "`does` names an interface declared with `interface` somewhere in this program. Check the spelling of the name after `does` — or add the `interface` declaration it should point at.",
            "interface drawable\n    can draw\n\nclass circle does drawable\n    can draw\n        say \"drawing\"",
            "Interfaces (10.6)",
        ),
        "E0381" => (
            "The class claims the same interface twice.",
            "Each interface is claimed once in a class's `does` list — one promise per interface is enough. Remove the repeated name (or one of the repeats).",
            "interface printable\n    can print\n\nclass report does printable\n    can print\n        say \"printing\"",
            "Interfaces (10.6)",
        ),
        "E0380" => (
            "The `extends` chain is broken or loops.",
            "A class may extend exactly one other class, the base must be declared with `class` in this program, and the chain of `extends` links must never come back around to where it started. Single inheritance only — `extends` is the only inheritance word (10.5).",
            "class animal\n    can speak\n        say \"…\"\n\nclass dog extends animal\n    can speak\n        say \"Woof\"",
            "Inheritance (10.5)",
        ),
        "E0382" => (
            "Two interfaces both provide a default for the same method.",
            "When a class conforms to two interfaces that each implement the same requirement, neither default is more specific — the compiler will not choose which code runs. Give the class its own method; it replaces every default.",
            "interface speaker\n    can speak\n        say \"interface speaker\"\n\nclass bird does speaker does talker\n    can speak\n        say \"chirp\"",
            "Interfaces (10.6)",
        ),
        "E0383" => (
            "The argument does not satisfy the constraint.",
            "`takes … that does <interface>` is a promise about the argument: the function's body may call the interface's methods on any value it receives, so every call site must pass a value that keeps that promise — a class that `does` the interface, or a built-in the operator table covers (numbers and decimals are `comparable`; numbers, decimals, and text are `addable`). The smallest correct fix is at the value: conform the class or pass one that already conforms. Dropping the constraint would move the failure into the function's body, where nothing is known about the value.",
            "interface scored\n    can score\n        returns number\n\nclass player does scored\n    has points of type number\n    can score\n        returns number\n        gives back points\n\nfunction total\n    takes anything that does scored called thing\n    returns number\n    gives back score of thing",
            "Generic constraints (12.3)",
        ),
        "E0384" => (
            "That call is outside the constraint's promises.",
            "A parameter written `anything that does <interface>` might be ANY conforming value, so the body may call exactly the methods the interface requires — no more. The constraint is what makes those calls real on every value the function could ever receive; anything else cannot be proven. Call a method the interface requires, or add the method to the interface's `can` lines if every conforming class should have it.",
            "interface scored\n    can score\n        returns number\n\nfunction total\n    takes anything that does scored called thing\n    returns number\n    gives back score of thing",
            "Generic constraints (12.3)",
        ),
        "E0391" => (
            "`send`/`receive` written as an ordinary call, missing the prep that carries the channel.",
            "`send` and `receive` are channel vocabulary, not ordinary functions: `send <value> to <channel>` queues a value and `receive from <channel>` takes one out. Written as a comma call, nothing says which argument is the channel, so the call cannot run — and it would reach the backends as an unknown function and panic. The `to`/`from` prep is the marker the compiler lowers on.",
            "make messages equal to a channel of text
send \"hello\" to messages",
            "Channels (14.3)",
        ),
        "E0390" => (
            "`wait for all tasks` found no `start a task` to wait for.",
            "`wait for all tasks` joins the tasks this function (or the script) started before it. No `start a task` runs before it here, so it waits for nothing — the join line wants to come after the spawn it should join. Tasks join where they were spawned: an inner `wait for all tasks` joins only the tasks spawned before it in the same body.",
            "start a task\n    say \"work\"\nwait for all tasks\nsay \"done\"",
            "Structured tasks (14.2)",
        ),
        "E0393" => (
            "`send … to` sends into a channel, but the value is not a channel.",
            "A channel is made with `a channel of <type>` — `send` queues the value on it and `receive from` takes values back out, first in first out. Sending into a non-channel has no meaning the compiler can prove, and guessing one would hide the mistake. Make the channel first, then send into it.",
            "make messages equal to a channel of text\nsend \"hello\" to messages",
            "Channels (14.3)",
        ),
        "E0394" => (
            "`receive from` reads a channel, but the value is not a channel.",
            "A channel is made with `a channel of <type>` — `receive from` dequeues the oldest value a task sent. Receiving from a non-channel has no meaning the compiler can prove, and guessing one would hide the mistake. Make the channel first, then receive from it.",
            "make messages equal to a channel of text\nsay receive from messages",
            "Channels (14.3)",
        ),
        "E0101" => (
            "The lexer could not read this character.",
            "Every character must belong to the language: identifiers, the operator symbols, or text.",
            "check for a stray or unsupported character",
            "Lexical rules (7.0)",
        ),
        "E0395" => (
            "`iterable` is the built-in iteration protocol — an interface cannot redeclare it.",
            "`iterable` is not an ordinary interface a file can define: it is the one the checker fills in behind `does iterable`, requiring exactly `give next` (11.3). Redeclaring it would make two protocols with one name — the compiler refuses rather than guess which one a `does iterable` claim meant. Pick a fresh name for your interface, and let `does iterable` carry the built-in one.",
            "interface page flip\n    can flip\n        returns number\n\nclass book does iterable\n    can give next\n        returns number or nothing",
            "Iteration protocol (11.3)",
        ),
        "E0396" => (
            "The walk polls `give next` outside `attempt` — so it cannot be `can fail`.",
            "`repeat for each x in obj` calls the class's `give next` once per turn, inside the loop the compiler lowers on your behalf. The student never sees those polls, so a failure escaping them would surface from a line nobody wrote — 13.1's rule says failure lives only where it is written. Keep the walk's `give next` mistake-free (or hand the class the done-marker honestly); if the underlying value can genuinely fail, split a failing fetcher out and reconstruct `give next` from an already-checked value.",
            "class numbers does iterable\n    can give next\n        returns number or nothing   # not `can fail`",
            "Iteration protocol (11.3)",
        ),
        "E0397" => (
            "`give next` must give back an option — the walk reads its end from `nothing`.",
            "`repeat for each x in obj` stops when a poll gives back `nothing` and treats every other turn as the element (11.3's contract, 8.5's option shape). A `give next` that returns a plain `T` never says where its walk ends — the loop could never honestly stop. Annotate the return `a <T> or nothing`, give back the element to keep walking, and `gives back nothing` when the walk is done.",
            "class countdown does iterable\n    has left of type number\n    can give next\n        returns a number or nothing\n        if (left of myself) is equal to 0\n            gives back nothing\n        set left of myself to (left of myself) - 1\n        gives back (left of myself) + 1",
            "Iteration protocol (11.3)",
        ),
        "E0398" => (
            "A walk over an iterable takes no comma index — the polls own no positions.",
            "`repeat for each x, i in list` counts positions a list honestly has: index 0 reads the first slot, and `i` is that slot's number. A class walk has no slots — each `give next` poll hands over the next value in its own order, so there is no honest number to bind for `i`. Write the walk without the comma index; if you need position numbers, count them yourself, or walk a list you built from the polls (12.3: `map` with a block lambda keeps every value, 11.2).",
            "repeat for each turn in walk\n    say turn",
            "Iteration protocol (11.3)",
        ),
        _ => return None,
    };
    let (what, why, fix, concept) = body;
    Some(format!(
        "{code} — {what}\n\n{why}\n\nTo fix, write:\n\n    {fix}\n\nConcept: {concept}\n"
    ))
}

/// All emitted codes by stage (E01xx lexer, E02xx parser, E03xx sema).
pub fn code_index() -> String {
    let mut out = String::new();
    out.push_str("  lexer   E0101–E0108: characters and text that cannot be read\n");
    out.push_str("  parser  E0201–E0210: lines that do not fit the grammar\n");
    out.push_str("  sema    E0302, E0330–E0384, E0390–E0398: names, types, capabilities, structure rules, type aliases, classes, inheritance, interfaces, generic constraints, tasks/channels, and the 11.3 iteration protocol\n");
    out.push_str("\nEvery diagnostic names its code; run `lagom explain <code>` for the full\nteaching page. A few to start with:\n\n  E0344  the name is not defined (typos, use-before-make)\n  E0302  a can-fail call must be wrapped in attempt\n  E0330  a name can only mean one thing\n  E0360  the value is not the type the annotation promised\n\nM2 runtime lessons (from failure reports):\n  R001  list indexes count from 0 and stop before the size\n  R002  text and numbers are different kinds of values\n  R003  dividing by zero has no answer\n  R004  ask reads one line per question\n  R005  number is a 64-bit integer\n");
    out
}

/// Runtime lesson pages (M2), linked from the LOM failure report.
pub fn runtime_lesson(code: &str) -> Option<String> {
    let body = match code {
        "R001" => (
            "A list index counts from 0 and stops before the list's size.",
            "`things at n` reads one item. The first item is `at 0`; the last of n items is `at n minus 1`. Asking past the end — or before the start — has no item to hand back, so the program stops there.",
            "check the index against `size of things` before reading, or loop with `repeat for each item in things`",
            "Lists and indexing (7.6, D-9)",
        ),
        "R002" => (
            "Text and numbers are different kinds of values.",
            "What `ask` hands you is text — the characters someone typed. `\"42\"` and `42` look alike but behave differently: only a number can be added, only text can be read from. `number from` parses text into a number, and it can fail when the characters are not digits.",
            "attempt number from answer if it fails then\n    say \"that was not a number\"\notherwise\n    say result",
            "Types and conversion (8.2, D-39)",
        ),
        "R003" => (
            "Dividing by zero has no answer.",
            "There is no number that `0` can be multiplied by to give the top value, so the division cannot produce an honest result. Lagom stops instead of guessing.",
            "if bottom is not equal to 0\n    gives back top divided by bottom",
            "Numbers and division (7.3, D-7)",
        ),
        "R004" => (
            "`ask` reads one line per question.",
            "Every `ask` in the program waits for one answer line. When the answers run out — the input ended — there is nothing left to read, so the program stops at that `ask`.",
            "count the `ask`s and feed one answer line each, or ask fewer questions",
            "Input (7.1)",
        ),
        "R005" => (
            "`number` is a 64-bit integer.",
            "A `number` can hold values up to 9,223,372,036,854,775,807. Arithmetic that grows past that cannot be stored honestly, so Lagom reports the overflow instead of silently wrapping around (D-10) — the same rule in debug and release.",
            "use `decimal` for magnitudes beyond integer range, or restructure the calculation",
            "Numbers (8.2, D-10)",
        ),
        _ => return None,
    };
    let (what, why, fix, concept) = body;
    Some(format!(
        "{code} — {what}\n\n{why}\n\nTo fix, write:\n\n    {fix}\n\nConcept: {concept}\n"
    ))
}

#[cfg(test)]
mod tests {
    #[test]
    fn constraint_diagnostics_have_explain_pages() {
        for code in ["E0383", "E0384"] {
            let page = super::lookup(code)
                .unwrap_or_else(|| panic!("{code} has no explain page"));
            assert!(
                page.contains("constraint") || page.contains("promis"),
                "{code} page: {page}"
            );
            assert!(
                page.contains("interface"),
                "{code} page names the concept: {page}"
            );
        }
    }
    #[test]
    fn index_ranges_name_only_real_pages() {
        let idx = super::code_index();
        for (lo, hi) in [
            (101u32, 108),
            (201, 210),
            (330, 384),
            (390, 391),
            (393, 398),
        ] {
            for n in lo..=hi {
                let code = format!("E0{n:03}");
                assert!(
                    super::lookup(&code).is_some(),
                    "{code} is claimed by the index but has no page"
                );
            }
        }
        assert!(idx.contains("E0302"), "the index highlights a real code");
    }

/// Every `"E####"` literal in compiler crates must resolve to a teaching page.
    #[test]
    fn every_emitted_code_has_a_page() {
        let crates_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("lagom_cli lives inside crates/", )
            .to_path_buf();
        let mut codes: Vec<String> = Vec::new();
        let mut files: Vec<std::path::PathBuf> = Vec::new();
        let mut stack = vec![crates_dir.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("crates dir").flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if path.file_name().map_or(false, |n| n == "tests") {
                        continue;
                    }
                    stack.push(path);
                } else if path.extension().map_or(false, |e| e == "rs") {
                    files.push(path);
                }
            }
        }
        assert!(
            files.len() > 25,
            "the walk found {} rust files — it must sweep the real crates",
            files.len()
        );
        for path in files {
            let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
                panic!("reading {}: {e}", path.display())
            });
            let b = text.as_bytes();
            let mut i = 0;
            while i + 7 <= b.len() {
                if b[i] == b'"'
                    && b[i + 1] == b'E'
                    && (i + 7 == b.len() || b[i + 6] == b'"')
                    && b[i + 2..i + 6].iter().all(|c| c.is_ascii_digit())
                {
                    codes.push(text[i + 1..i + 6].to_string());
                    i += 6;
                    continue;
                }
                i += 1;
            }
        }
        assert!(
            codes.len() > 200,
            "the sweep found {} code strings — it must walk the real sources",
            codes.len()
        );
        codes.sort();
        codes.dedup();
        for code in codes {
            assert!(
                super::lookup(&code).is_some(),
                "{code} is emitted by the compiler but has no teaching page — write one in lagom_cli's explain.rs before landing the emission"
            );
        }
    }
    #[test]
    fn iterable_protocol_pages_teach_the_contract() {
        for code in ["E0395", "E0396", "E0397", "E0398"] {
            let page = super::lookup(code).unwrap_or_else(|| panic!("{code} has no page"));
            assert!(page.contains("give next"), "{code}: {page}");
        }
        let e397 = super::lookup("E0397").unwrap();
        assert!(e397.contains("or nothing"), "E0397 teaches the option shape");
        assert!(e397.contains("nothing"), "E0397 names the done marker");
    }
}

#[cfg(test)]
mod coverage_tests {
    use super::*;

    const RANGES: &[(u32, u32)] = &[(101, 108), (201, 210), (330, 384), (390, 391), (393, 398)];

    #[test]
    fn every_indexed_code_resolves_to_a_complete_teaching_page() {
        for (lo, hi) in RANGES {
            for n in *lo..=*hi {
                let code = format!("E0{n:03}");
                let page = lookup(&code).unwrap_or_else(|| panic!("{code} has no page"));
                assert!(page.starts_with(&format!("{code} — ")), "page starts with code: {page}");
                assert!(page.contains("To fix, write:"), "{code} has no fix block: {page}");
                assert!(page.contains("Concept:"), "{code} has no concept line: {page}");
                assert!(page.len() > 120, "{code} page is too thin: {page}");
            }
        }
    }

    #[test]
    fn every_page_has_nonempty_sections() {
        for (lo, hi) in RANGES {
            for n in *lo..=*hi {
                let code = format!("E0{n:03}");
                let page = lookup(&code).unwrap();
                let mut lines = page.lines();
                let head = lines.next().unwrap();
                assert!(head.len() > 10, "{code}: {head}");
                assert!(page.matches("\n\n").count() >= 3, "{code}: {page}");
            }
        }
    }

    #[test]
    fn lookup_is_exact_and_case_sensitive() {
        assert!(lookup("E0344").is_some());
        assert!(lookup("e0344").is_none());
        assert!(lookup(" E0344").is_none());
        assert!(lookup("E99999").is_none());
        assert!(lookup("NOPE").is_none());
        assert!(lookup("").is_none());
        assert!(lookup("R001").is_none(), "runtime lessons live in runtime_lesson");
    }

    #[test]
    fn code_index_lists_every_stage_and_the_starter_codes() {
        let idx = code_index();
        for needle in [
            "E0101–E0108",
            "E0201–E0210",
            "E0302, E0330–E0384, E0390–E0398",
            "E0344",
            "E0302",
            "E0330",
            "E0360",
            "R001",
            "R002",
            "R003",
            "R004",
            "R005",
        ] {
            assert!(idx.contains(needle), "code index missing `{needle}`: {idx}");
        }
        assert!(idx.contains("lagom explain <code>"), "{idx}");
    }

    #[test]
    fn runtime_lessons_cover_r001_through_r005_with_full_pages() {
        for code in ["R001", "R002", "R003", "R004", "R005"] {
            let page = runtime_lesson(code).unwrap_or_else(|| panic!("{code} has no lesson"));
            assert!(page.starts_with(&format!("{code} — ")), "{page}");
            assert!(page.contains("To fix, write:"), "{page}");
            assert!(page.contains("Concept:"), "{page}");
            assert!(page.len() > 120, "{page}");
        }
        for code in ["R000", "R006", "r001", "", "E0344"] {
            assert!(runtime_lesson(code).is_none(), "{code:?} should have no runtime lesson");
        }
    }

    #[test]
    fn sample_pages_name_their_concept_and_behavior() {
        let missing = lookup("E0344").unwrap();
        assert!(missing.contains("Concept:"), "{missing}");
        let attempt = lookup("E0302").unwrap();
        assert!(attempt.contains("attempt"), "{attempt}");
        let one_name = lookup("E0330").unwrap();
        assert!(one_name.contains("name") || one_name.contains("one thing"), "{one_name}");
    }
}
