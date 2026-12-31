# Lagom for AI assistants

Paste this file into an AI chat before you ask it to write, fix, or explain Lagom code.

Lagom is a general-purpose, statically typed, natively compiled language. Its syntax is word-based English (`make`, `say`, `if`, `repeat`, `takes`) over a small deterministic grammar. Source files end in `.lagom`. Lagom has **no braces, no semicolons, and no dot syntax**.

## Hard rules

- **Indentation makes blocks** (4 spaces per level; any consistent width ≥ 2 is accepted). There is no `end`.
- **Comments:** `#` to end of line. `##` is a doc comment that attaches to the next declaration.
- **One statement per line.** A statement continues on the next line only when the line ends mid-expression (for example after `plus`) and the next line is more indented.
- **Names are lowercase words**, and multi-word names are normal: `make top score equal to 10`, `takes a list of text called names`, `function calculate average`. A name cannot contain a reserved word.
- **Keywords are lowercase words and phrases and cannot be names.** Never use any word or phrase printed by `lagom words` in a name; the important traps are type words (`number`, `decimal`, `text`, `boolean`, `random`), statement and expression words (`make`, `if`, `repeat`, `takes`, `returns`, `gives back`, `can fail`, `attempt`, `use`, `structure`, `kind`, `class`, `can`, `interface`, `does`, `extends`, `true`, `false`, `nothing`, `a list of`, `a map from`, `and`, `or`, `not`), and `where`, `it`, `taking`, `giving back` (which `lagom words` omits).
- **Strings** use double quotes with `{expr}` interpolation: `say "score is {score}"`. Escapes: `\n`, `\t`, `\"`, `\\`. Do not put a string literal inside `{...}`; bind it to a name first.
- Conditions must be `boolean` (no truthiness). `true` and `false` are the boolean literals.

## Hello world and branches

```lagom
say "Hello, world!"

make age equal to 15
if age is greater than 13
    say "You can join!"
otherwise if age is greater than 5
    say "Kids area."
otherwise
    say "Too young."
```

## Variables and operators

```lagom
make name equal to "Ada"              # immutable binding
make changing score equal to 0        # mutable binding
set score to 10
increase score by 5                   # 15
decrease score by 2                   # 13

make total equal to 7 plus 5          # 12 (+ - * / also work; times, minus, divided by)
make half equal to 5 divided by 2     # 2.5 (true division makes a decimal)
make whole equal to 5 divided evenly by 2   # 2 (floor division)
make rest equal to 17 modulo 5        # 2 (also: remainder of 17 and 5)
```

Comparisons (numbers, decimals, and text): `is equal to`, `is not equal to`; ordering for numbers only: `is greater than`, `is less than`, `is at least`, `is at most`. Logic: `and`, `or`, `not`. Precedence: `* /` then `+ -` then comparisons then `not` then `and` then `or`; use `( )` to group.

## Loops

```lagom
repeat 3 times using i
    say i

make changing n equal to 3
repeat while n is greater than 0
    decrease n by 1
    say n

make names equal to a list of "Ana", "Bo"
repeat for each name, position in names
    say "{position}: {name}"
    if position is equal to 0
        next
    if position is equal to 5
        stop
```

`stop` leaves the loop; `next` skips to the next turn. `repeat for each name in names` works without an index. `repeat N times` needs a literal number; for a variable count use `repeat while` with a counter.

## Functions and calls

```lagom
function add
    takes number called left
    takes number called right
    returns a number
    gives back left plus right

say add 2 and 3
say add (2), 3
say add with left 2 and right 3
```

- Clauses come first, in order: one `takes T called name` per parameter, optional `returns T`, optional `can fail` (async `can wait` is reserved but is not implemented in this compiler). The body is indented. `gives back expr` returns a value.
- **Calls flow without parentheses:** `f arg`, `f of arg`, `f a and b`, `f (a plus b), c`, or labeled `f with name value`. Parenthesize compound or boolean arguments.
- **Methods are plain calls with the receiver first.** There is no dot syntax: `bump counter`, `bump of counter`, `add 5 to counter`.
- In an expression, wrap comparisons and boolean expressions in parentheses: `say (a is greater than b)`.
- Always write explicit `takes` and `returns` types.

## Input

```lagom
make answer equal to ask "Your age: "
attempt number from answer if it fails then
    say "that was not a number"
otherwise
    say "next year you will be {result plus 1}"
```

## Errors: failures are values

```lagom
function divide
    takes number called top
    takes number called bottom
    returns a decimal
    can fail
    if bottom is equal to 0
        fail with "cannot divide by zero"
    gives back top divided by bottom

attempt divide 10 and 0 if it fails then
    say problem                    # failure value is bound to `problem`
otherwise
    say result                     # success value is bound to `result`

attempt divide 10 and 2 as failure
    say failure
otherwise
    say result

function half
    takes number called top
    returns a decimal
    can fail
    attempt divide top and 2 and pass the problem on
    gives back result
```

Every call to a `can fail` function must be handled: `attempt … if it fails then … otherwise …`, `attempt … as name` with an indented handler (and optional `otherwise`), or `attempt … and pass the problem on` inside a function that is itself `can fail`.

## Types and values

```lagom
make count equal to 3 of type number
make names equal to a list of "Ana", "Bo" of type a list of text
make ages equal to a map from "ana" to 11, "bo" to 12 of type a map from text to number
make pair equal to a pair of 3 and "x"
a type called score is a number
```

Built-in types: `number` (64-bit whole number), `decimal`, `text`, `boolean`, `a list of T`, `a map from K to V`, `a pair of A and B`, `a T or nothing` (same type as `T?`), `a channel of T`. Type aliases: `a type called name is a type`.

- Annotate with `of type T`; parameters use `takes T called name`.
- Lists, maps, structures, and pairs are **values**: assignment copies them. Class objects are references and compare by identity; other values compare structurally.
- `number` overflow stops the program (an uncatchable panic). An out-of-range list or text index is a catchable failure: handle it with `attempt`.

### Collections (0-based)

```lagom
make changing xs equal to a list of 10, 20, 30
set xs at 1 to 99
say xs at 0
say size of xs
say first of xs                      # an option: the value or nothing
say sort xs                          # sorted copy
make raised equal to map xs using it plus 1         # apply to each item
say raised
make big equal to keep xs where it is greater than 15
say big
make total equal to combine xs with start 0 using start plus it
say total

make changing stock equal to a map from "pen" to 9
say stock at "pen"
set stock at "ink" to 4
repeat for each entry in stock
    match entry
        when a pair of key and value
            say "{key} = {value}"
```

Lists, maps, and structures are values: to use `set`, `increase`, or `decrease` on one (including `set xs at i to v` and struct field updates), its binding must be `make changing`. Class objects are references, so their fields can change through an ordinary `make` binding. There are no empty `a list of` / `a map from` literals: make an empty list with `keep a list of 0 where it is greater than 1`, and start an empty map from a sentinel entry (for example `a map from "" to ""`) that you skip when iterating. A map lookup for a missing key is not a failure; it evaluates to `nothing`.

### Structures and kinds

```lagom
structure player
    has name of type text
    has score of type number

make changing p equal to a player with name "Ada" and score 0
increase score of p by 5
say name of p
say p                                 # player(Ada, 5)

kind shape
    is a circle with radius of type number
    is a blank

function describe
    takes shape called s
    returns a text
    match s
        when a circle with radius r
            gives back "circle of radius {r}"
        when blank
            gives back "empty"

make c equal to a circle with radius 3
make e equal to a blank
say describe of c
```

`match` must cover every variant. Options use the same `match`: `when nothing` and `when something with value v`.

### Options

```lagom
make xs equal to a list of 5, 6
make head equal to first of xs
if head is nothing
    say "empty"
otherwise
    say head plus 1                   # narrowed to number here
if head is something
    say "has a value"
match head
    when nothing
        say "none"
    when something with value v
        say v times 10
```

An option prints as its value or `nothing`. For an empty option with a known type, write `make empty equal to nothing of type text?`.

### Lambdas and higher-order functions

```lagom
make double equal to taking n giving back n times 2
make square equal to a function taking n
    gives back n times n

make xs equal to a list of 1, 2, 3
make doubled equal to map xs using double
say doubled
make squared equal to map xs using taking n giving back n times 2
say squared
make big equal to keep xs where it is at least 2
say big
make total equal to combine xs with start 0 using start plus it
say total
```

`it` is the current item. `combine` takes two names: the accumulator (from `with start 0`) and `it`. Bind a `map`/`keep`/`combine` result to a name before passing it to `say`, or parenthesize it: `say (map xs using it plus 1)` works, while `say map xs using it plus 1` does not.

### Classes, interfaces, inheritance

```lagom
interface printable
    can show

class counter does printable
    has count of type number
    construction
        takes number called start
        set count of myself to start
    can bump
        increase count of myself by 1
    can show
        say "count {count of myself}"

make c equal to a new counter with start 3
bump c
show of c

class animal
    can speak
        say "..."

class dog extends animal
    can speak
        say "Woof"

make d equal to a new dog
speak of d

class file handle
    has name of type text
    before last reference disappears
        say "closing {name of myself}"
```

- `class` fields are `has name of type T`; methods are `can name` with an indented body; `myself` is the receiver.
- Without a `construction` clause, create with `a new C with field value and other value`. With a `construction` clause, match its `takes` names at `a new C with ...`; a construction must set every field. A subclass with no new fields inherits the base `construction` clause. A subclass that adds fields uses direct field initialization (`a new child with x 1 and y 2`), and the base class should then have no `construction` clause.
- `class dog extends animal` gives single inheritance; an override replaces a method. `extends` and `does` can be combined.
- `interface name` lists method requirements. A class implements them with `does interface name` and matching `can` methods.
- `has shared count of type number guarded by a lock` marks a field touched only through methods; the lock is held for the whole method body.
- `before last reference disappears` runs when the last reference to an object goes away (like a destructor). It cannot fail.

### Generics

```lagom
interface printable
    can show

class tag does printable
    has label of type text
    can show
        say label of myself

function first item
    takes a list of some type called items
    returns some type?
    gives back first of items

function print twice
    takes anything that does printable called item
    show of item

make t equal to a new tag with label "sale"
print twice t
say first item a list of 7, 8
```

`anything` and `some type` both name an inferred type parameter; `some type` is the explicit spelling. Constraints use `that does interface name`.

## Modules and built-in functions

`use module` enables a module; `use module for name, name` imports specific names. Some built-ins need their module.

- **Always available (standard):**
  - `say value`, `ask "prompt"` (reads one line of text)
  - `size of list/map/text`, `first of list` (returns an option), `x at i` / `list at i` / `map at key`
  - `split text and separator` (returns a list of text), `join list of text` (concatenates with no separator), `trim text`, `uppercase text`, `lowercase text`, `sort list`
  - `map list using f`, `keep list where ...`, `combine list with start v using acc plus it`
  - `number from text` (can fail), `decimal from text` (can fail), `text from value`
  - `random from 1 to 100`
- **`use math`:** `square root of n`, `floor n`, `bigger of a and b`, `smaller of a and b`
- **`use files`:** `open file at "path"` (can fail, returns the file's text), `write file text at "path"` (can fail), `append file text at "path"` (can fail), `delete file at "path"` (can fail), `file exists at "path"` (boolean), `file size at "path"`
- **`use json`:** `json from text` (can fail), `json text from value`
- **`use text`:** `starts with text and prefix`, `ends with text and suffix`, `replace text and old and new`
- **`use csv`:** `parse csv text` (can fail; answers a list of rows of text), `csv text from rows` (formats rows of text, final newline per row)
- **`use environment`:** `environment variable "NAME"` (answers text or nothing), `environment variables` (map snapshot); read-only
- **`use time`:** `current time` (Unix milliseconds), `monotonic time` (milliseconds for durations), `utc time from milliseconds` (ISO-8601 UTC text)
- **`use errors`:** `error from text`, `annotate error message and context` (answers text for `fail with`)
- **`use testing`:** `ensure equal a and b`, `ensure different a and b` (trap on failure with the left/right values; use inside `test` blocks)

```lagom
use files
attempt write file "hello\n" at "notes.txt" if it fails then
    say problem
otherwise
    say "saved"
attempt open file at "notes.txt" if it fails then
    say problem
otherwise
    say result
```

```lagom
use json
make record equal to a map from "name" to "Ada"
say json text from record            # {"name": "Ada"}
attempt json from "[1, 2, 3]" if it fails then
    say problem
otherwise
    say result                       # [1, 2, 3]
```

`json from` returns a JSON value: `say` prints it, `size of` works on arrays and objects, and a JSON object is indexed with a text key (`result at "a"`). A JSON array cannot be indexed with a number key through `at`; print it or use `size of`.

## Tasks, channels, and network

```lagom
make jobs equal to a channel of number
make results equal to a channel of number
start a task
    make job equal to receive from jobs
    make doubled equal to job times 2
    send doubled to results
send 21 to jobs
wait for all tasks
say receive from results

start a task keep going
    say "this task's failure is ignored"
wait for all tasks
```

- `a channel of T` makes a typed FIFO channel. `send value to channel` queues a value; `receive from channel` takes it. `receive from` an empty channel fails, and tasks run at the join, so send before `wait for all tasks`.
- `start a task` queues a task; `wait for all tasks` runs all queued tasks in spawn order. Tasks also finish at the end of the enclosing function. `keep going` stops a task's failure from failing the join.
- Network built-ins (all can fail except `close` and `port of`): `open listener at port`, `expect connection from listener`, `open connection at port to "host"`, `put text at connection`, `take from connection`, `close handle`, `port of listener`.

```lagom
attempt open listener at 8093 if it fails then
    say problem
otherwise
    make listener equal to result
    attempt expect connection from listener if it fails then
        say problem
    otherwise
        make connection equal to result
        attempt put "hello" at connection if it fails then
            say problem
        otherwise
            close connection
    close listener
```

## Expert features

```lagom
function measure
    takes an owned text called s
    returns a number
    within owning
        gives back size of s

function peek
    takes a borrowed text called s
    returns a number
    within owning
        gives back size of s

within owning
    make greeting equal to "hello"
    say measure greeting
    say peek "world"
```

- `takes an owned T called x` moves the argument into the call; `takes a borrowed T called x` only borrows it. Functions with ownership modes must be called inside `within owning`.
- Shared class fields: `has shared count of type number guarded by a lock`.
- `unsafe because <reason>` opens a region for C calls and raw operations. A bare `unsafe` is a compile error.
- C library calls and exports:

```lagom
from the C library "libc"
    function absolute
        is called "labs"
        takes a C number called n
        returns a C number

unsafe because calling libc for the absolute value
    say absolute 0 - 42
```

C types are `C number`, `C decimal`, and `C string`. `export function name` exposes a function with the C ABI; `lagom build file.lagom --library` writes a shared library and header.

- Compile-time values:

```lagom
at compile time
    function triple
        takes a number called n
        returns a number
        gives back n times 3
    make limit equal to triple 14
say limit
```

## Tests

```lagom
test "addition works"
    check that 2 plus 2 is equal to 4

test "addition is commutative"
    try many random n from 1 to 100, m from 1 to 100
        check that n plus m is equal to m plus n
```

`check that <comparison>` asserts a comparison anywhere; `lagom test file.lagom` runs `test` blocks. `try N random name from a to b` (or `try many random ...`) repeats a trial with random values.

## Command line

`lagom run file.lagom` (add `--release`), `lagom check file.lagom`, `lagom test file.lagom`, `lagom fmt file.lagom --write`, `lagom build file.lagom -o app`, `lagom new name`, `lagom explain <code>`, `lagom words`, `lagom run --trace file.lagom` (step-by-step explanation of a run).

## Common mistakes to avoid

- `=` or `==`: writing a binding is `make x equal to v`; comparing is `is equal to`.
- `x.foo()` or `foo(x)`: write `foo x`, `foo of x`, or `foo (x), y`.
- Mutating a list, map, or structure without `changing`: write `make changing x equal to ...` first.
- Unparenthesized conditions or combinators as call arguments: write `say (x is greater than 0)` and `say (map xs using it plus 1)`.
- Using `files`, `json`, or `math` functions without `use files`, `use json`, or `use math`.
- Curly braces `{ }`, semicolons `;`, and dots `.` are not Lagom syntax (except `{expr}` inside text).
