# Tree-walker interpreter: scope and design

Stage-0 design document. Scopes the interpreter that gets Ember
from "type-checks" to "runs." Target: ~4–6 weeks of focused work.

This is the playground tool, not the production runtime. It does
not validate the performance pitch. It does validate correctness
of MVS + inout semantics, and it is sufficient to host a
self-hosted compiler later (because a compiler is synchronous
code that doesn't need actors).

---

## Purpose

**What it does.**
- Parses and type-checks an Ember source file using the existing
  checker.
- Walks the AST and executes it.
- Supports the subset of Ember needed to write:
  - Small playground programs (tic-tac-toe, a JSON parser,
    a CLI calculator).
  - The Ember-in-Ember compiler (Phase X.2 in the prior plan).
- Honors MVS semantics correctly. Values copy/move as the
  design specifies; inout is exclusive mutable access; let
  is immutable, var is mutable.

**What it explicitly does NOT do.**
- No actors. Actor method calls are unsupported in v0.
- No async, nurseries, `await`, `try`, `throw`/`compensate`
  beyond sync error propagation. A function declared `async`
  is treated as sync.
- No concurrency of any kind. Single-threaded eval loop.
- No performance. Deep-cloning values on every assignment is
  acceptable. O(n) field lookups are acceptable. The point is
  "it runs," not "it runs fast."
- No incremental reload, no REPL in v0. Scripted runs only.

**The one discipline that's not negotiable.** MVS semantics must
be correct. If `let b = a; b.field = 5` mutates `a`, the
interpreter has a bug and every program written against it
develops latent divergence from the real compiler. Cutting
corners on MVS is what turns a useful tree-walker into a
landmine.

---

## Crate layout

The existing `checker/` crate is `bin`-only. To reuse its AST,
lexer, parser, and type checker from a separate interpreter
binary, we convert the top level into a Cargo workspace.

```
ember/
├── Cargo.toml            — [workspace] members = ["checker", "interp"]
├── checker/
│   ├── Cargo.toml        — now lib + bin
│   └── src/
│       ├── lib.rs        — new: pub mod ast, env, check, lexer, parser, stdlib
│       ├── main.rs       — existing CLI, now uses ember_checker::*
│       ├── ast.rs, env.rs, check.rs, lexer.rs, parser.rs, stdlib.rs, tests.rs
│       └── ... (unchanged)
└── interp/
    ├── Cargo.toml        — [dependencies] ember_checker = { path = "../checker" }
    └── src/
        ├── main.rs       — `ember-run file.em` CLI
        ├── value.rs      — Value enum + Clone + Debug + Eq
        ├── env.rs        — Env / Scope / Binding with Rc<RefCell<Value>>
        ├── eval.rs       — one eval fn, one arm per Expr variant
        ├── ffi.rs        — println, read_line, fs, args, exit
        ├── error.rs      — RuntimeError
        └── tests.rs      — integration tests: parse→check→eval
```

### Conversion steps (before writing eval)

1. Add `ember/Cargo.toml` workspace file.
2. Add `checker/src/lib.rs` re-exporting the existing modules
   as `pub mod`.
3. Change `checker/Cargo.toml` to include `[lib]` target.
4. Update `checker/src/main.rs` to `use ember_checker::*` instead
   of the crate-local `mod` imports. (Or leave main.rs as-is; the
   `mod` declarations inside `main.rs` coexist with `lib.rs` but
   are clumsy — cleaner to convert.)
5. Create `interp/` crate. Empty `main.rs`: parse workspace
   before adding dependencies.
6. Verify `cargo build --workspace` and `cargo test --workspace`
   still pass all 24 checker tests.

**Budget for conversion:** 2–3 hours. It's plumbing, not design.

---

## Value representation

**The core decision.** Values at runtime are a tagged enum. All
heap-allocated types (record, sum, dict, array, str) own their
contents by value — not `Rc`, not `Box<dyn>`. Cloning a Value
deep-clones its contents. This is the MVS-correct choice and
it is the boring choice.

```rust
// interp/src/value.rs
use std::collections::BTreeMap;
use std::rc::Rc;
use std::cell::RefCell;

#[derive(Clone, Debug)]
pub enum Value {
    Int(i64),
    Bool(bool),
    Str(String),
    Unit,
    Never,                                   // uninhabited; used by throw/panic
    Record(BTreeMap<String, Value>),
    Sum { variant: String, payload: Vec<Value> },
    Array(Vec<Value>),
    Dict(BTreeMap<Key, Value>),              // keys restricted to Int/Str/Bool
    Inout(InoutRef),                         // see below
    Slot(SlotRef),                           // linear: can insert exactly once
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Key { Int(i64), Str(String), Bool(bool) }

#[derive(Clone, Debug)]
pub struct InoutRef {
    pub cell: Rc<RefCell<Value>>,
    // No lifetime tracking at runtime — the checker has already
    // proven exclusivity at compile time. Runtime just honors it.
}

#[derive(Clone, Debug)]
pub struct SlotRef {
    pub cell: Rc<RefCell<Option<Value>>>,    // None until insert; Some after
    pub consumed: Rc<RefCell<bool>>,
}
```

### The Rc<RefCell<Value>> trick — why it preserves MVS

- A **binding** (`let x = 5` or `var x = 5`) owns a fresh
  `Rc<RefCell<Value>>`. That cell holds the value.
- On `Var("x")` (read): `cell.borrow().clone()` — deep clone out.
  The caller gets an independent copy. If it mutates the copy,
  the binding is unaffected. This is MVS.
- On `Assign { target, value }`: `cell.borrow_mut() = value`.
  The binding's cell updates in place. Other copies of the
  previous value are unaffected.
- On `Borrow("x")` (i.e. `&x`): produce `Value::Inout(InoutRef
  { cell: cell.clone() })`. The Rc is cloned, meaning the
  inout *shares* access to the binding's cell. This is the only
  place a Value holds a shared reference to another Value's
  storage.
- `let b = a` where `a` is a regular value: `clone()` deep-copies
  a into b's new cell. Independent.
- `let b = a` where `a: Inout(InoutRef)`: `clone()` clones the
  InoutRef, which clones the Rc. Both a and b point to the
  same underlying cell. This is the reborrow semantics. Correct.

### What this buys us

- MVS is preserved structurally. The only place Values share
  storage is inside `InoutRef`, and that's intentional — that's
  what inout *means*.
- The type checker has already proved exclusivity. The runtime
  doesn't need to enforce it; borrow/borrow_mut panics from
  RefCell serve as a post-hoc sanity check that the checker
  isn't wrong. Treat RefCell panics at runtime as interpreter
  bugs, not user bugs.
- No `unsafe`. Whole interpreter is safe Rust.

### What this costs

- Deep clones on every `let`, every argument pass (for non-inout
  args), every Seq step that produces a value. For small values
  (Int, small records) this is fine. For large arrays it's O(n).
- A future optimization is COW or small-buffer optimization,
  but that is out of scope for the tree-walker. If a program
  is too slow, the answer is "use the compiled backend."

---

## Environment model

```rust
// interp/src/env.rs

pub struct Env {
    scopes: Vec<Scope>,
}

struct Scope {
    bindings: Vec<(String, Binding)>,        // Vec not Map — shadowing cares
    // Linear-use tracking for Slot: mirrors check.rs's `consumed`.
}

struct Binding {
    cell: Rc<RefCell<Value>>,
    mutable: bool,
}
```

### Operations

- `push_scope() / pop_scope()`: stack discipline around blocks,
  fn calls, match arms, let bodies.
- `bind(name, value, mutable)`: insert a fresh `Rc<RefCell<Value>>`
  into the current scope.
- `lookup(name) -> &Binding`: walk scopes from innermost; error
  if not found (should not happen — checker rejected).
- `lookup_cell(name) -> Rc<RefCell<Value>>`: for `&x` (borrow).
  Clones the Rc.

### Function calls

Each `Call { f, args }`:

1. Evaluate each arg. Inout args (those where the fn signature
   expects `Ty::Inout(_, _)`) evaluate to `Value::Inout(_)` —
   typically from a preceding `&x`. Non-inout args evaluate to
   a plain value and are deep-cloned in.
2. Look up `f` in `program.fns` and `program.fn_bodies`.
3. Push scope; bind each parameter name to its value. For inout
   params, the binding's cell is the InoutRef's cell (same Rc).
   For value params, the binding's cell is fresh, holding a deep
   clone of the arg.
4. Eval the body. Return its value.
5. Pop scope.

### Recursion

Straightforward — each recursive call pushes a new scope with
its own parameter bindings. Stack depth is bounded by Rust's
stack, not by Ember's. In v0 we accept that. Tail-call
optimization is not implemented.

---

## Evaluator

```rust
// interp/src/eval.rs

pub struct Evaluator {
    program: Program,
    env: Env,
}

impl Evaluator {
    pub fn eval(&mut self, e: &Expr) -> Result<Value, RuntimeError> {
        match e {
            Expr::IntLit(n) => Ok(Value::Int(*n)),
            Expr::BoolLit(b) => Ok(Value::Bool(*b)),
            Expr::StringLit(s) => Ok(Value::Str(s.clone())),
            Expr::UnitLit => Ok(Value::Unit),
            Expr::Panic => Err(RuntimeError::Panic("panic".into())),
            // ... one arm per Expr variant
        }
    }
}
```

### Cases, by difficulty

**Trivial.** IntLit, BoolLit, StringLit, UnitLit, Panic, Var,
Let (non-inout), Seq, If, Not, BinOp, Array, Tuple.

**Moderate.** Assign (mutability + cell update), Field (record
access, inout projection), RecordLit (construct BTreeMap).

**Rule-carrying.** Borrow (&x produces Inout), Call
(parameter binding with inout preservation), Match (pattern
binding with inout projection — Rule 1).

**Tricky.** DictEntry (returns Entry value), SlotInsert
(linear consumption), Match on Entry (Rule 2 runtime semantics).

**Skipped in v0.** Throw, Variant with ty="_" (the shorthand),
anything involving async/actor/nursery.

### Rule-carrying cases, detail

#### `Expr::Borrow(name)` → `Value::Inout(InoutRef { cell: ... })`

```rust
Expr::Borrow(name) => {
    let binding = self.env.lookup(name)?;
    if !binding.mutable && !matches!(*binding.cell.borrow(), Value::Inout(_)) {
        return Err(RuntimeError::NotMutable(name.clone()));
    }
    // If the binding is already an Inout (reborrow), clone the Rc through.
    let inner_cell = match &*binding.cell.borrow() {
        Value::Inout(r) => r.cell.clone(),
        _              => binding.cell.clone(),
    };
    Ok(Value::Inout(InoutRef { cell: inner_cell }))
}
```

This preserves the invariant that `InoutRef::cell` always
points to the actual storage, never to an intermediate Inout.

#### `Expr::Match` with inout scrutinee (Rule 1)

When scrutinee evaluates to `Value::Inout(InoutRef { cell })`:
- For each arm, pattern-bind on the underlying sum value
  (`cell.borrow()`).
- For variant-pattern bindings, project inout: the bound name
  gets `Value::Inout(InoutRef { cell: <path into payload> })`.
  Because record/sum payloads are stored inline in Value, not
  behind their own Rc, "project into payload" requires a new
  Rc strategy for payload storage... see caveat below.

**Caveat.** Value as defined above stores Sum payloads inline
(`Vec<Value>`). Projecting inout into a payload means handing
out a reference to an interior element. With `Vec<Value>` and
no Rc around it, we can't safely do that — borrowing the cell,
then indexing into its Vec, then producing a new Rc pointing
at a Vec element is not what Rc does.

**Resolution for v0.** Sum payloads and Record fields are each
stored as `Rc<RefCell<Value>>`, not bare `Value`. This adds a
layer of indirection per field/payload-slot but makes interior
inout projection a straightforward `Rc::clone`.

Revised Value:

```rust
pub enum Value {
    Int(i64), Bool(bool), Str(String), Unit, Never,
    Record(BTreeMap<String, Cell>),          // Cell per field
    Sum { variant: String, payload: Vec<Cell> },  // Cell per slot
    Array(Vec<Cell>),                        // Cell per elem
    Dict(BTreeMap<Key, Cell>),               // Cell per value
    Inout(InoutRef),
    Slot(SlotRef),
}
pub type Cell = Rc<RefCell<Value>>;
```

This keeps MVS intact because:
- A Cell is not shared by default — a new one is allocated per
  field/element during record/sum/array/dict construction.
- `let b = a` still deep-clones every Cell into a new Cell with
  a fresh Rc, so b's cells are independent from a's.
- The only sharing happens through explicit `&x` (borrow).

Deep-cloning a Value now means: for each Cell, create a new Cell
holding a clone of its contents. Recursive but mechanical.

#### `Expr::Call` with inout args (Rule 3)

The type checker has already verified that inout args are
preceded by `&x`. At runtime:

1. Evaluate each arg in order. Inout args produce `Value::Inout`.
2. When binding parameters, if the param type is `Ty::Inout(_)`,
   the binding's cell IS the InoutRef's cell (shared). If the
   param is a plain value type, deep-clone the arg into a fresh
   cell.
3. Recurse naturally — recursive inout threads the cell through.

---

## Pattern matching

Patterns bind new names in the arm's scope. Scrutinee value plus
pattern structure determines the bindings.

```rust
fn match_pattern(
    pat: &Pattern,
    scrut: &Value,
    env: &mut Env,
    inout_region: Option<Rc<RefCell<Value>>>,
) -> Result<bool, RuntimeError> {
    // Returns Ok(true) if the pattern matches and bindings have
    // been installed in `env`. Ok(false) means try next arm.
    // Err is a runtime type error — shouldn't happen post-check.
}
```

### Cases

- `Pattern::Wild`: matches anything, no binding.
- `Pattern::IntLit(n)`: matches if scrut == Int(n).
- `Pattern::StringLit(s)`: matches if scrut == Str(s).
- `Pattern::Bind(name)`: always matches. If inout_region is Some,
  bind name to `Value::Inout(InoutRef { cell: region })`.
  Otherwise bind name to a fresh cell holding `scrut.clone()`.
- `Pattern::Variant { variant, sub }`: matches only if scrut is
  `Sum { variant: v, payload }` with v == variant. For each sub-
  pattern, recurse with payload[i] and (if inout_region is Some)
  with the corresponding payload cell as the new region.
- `Pattern::Tuple`, `Pattern::List`: payload slots are cells,
  recurse with each.

### Entry and Slot (Rule 2 at runtime)

When scrutinee is from `DictEntry { dict, key }`:
- The interpreter evaluates the entry by examining the dict:
  - If key is present: produce `Sum { variant: "Occupied",
    payload: vec![<cell pointing into dict[key]>] }`.
  - If absent: produce `Sum { variant: "Vacant", payload:
    vec![<slot reference>] }` where the slot's insert writes
    into dict[key].
- The match arm then binds the projected payload cell as
  `Value::Inout` (Occupied) or `Value::Slot` (Vacant).

---

## FFI / stdlib (ambient bindings)

The interpreter needs a tiny set of host functions for the
playground. Each is registered as a fn in `program.fns` with
a signature, and the interpreter's Call case special-cases
these names before dispatching to user-defined bodies.

```rust
// interp/src/ffi.rs

pub fn builtins() -> Vec<(&'static str, FnSig)> {
    vec![
        // IO
        ("println",   sig1(Ty::Str, Ty::Unit)),
        ("print",     sig1(Ty::Str, Ty::Unit)),
        ("read_line", sig0(Ty::Str)),
        // Filesystem (synchronous, for compiler self-hosting)
        ("read_file", sig1(Ty::Str, Ty::Str)),
        ("write_file", sig2(Ty::Str, Ty::Str, Ty::Unit)),
        // Process
        ("args",      sig0(Ty::named("Array"))),
        ("exit",      sig1(Ty::Int, Ty::Never)),
        // String methods (already registered in stdlib.rs;
        //  now need real implementations)
        ("starts_with", sig2(Ty::Str, Ty::Str, Ty::Bool)),
        ("ends_with",   sig2(Ty::Str, Ty::Str, Ty::Bool)),
        // Numeric
        ("int_to_str", sig1(Ty::Int, Ty::Str)),
        ("str_to_int", sig1(Ty::Str, Ty::Int)),
    ]
}
```

These are registered into `Program` at interp startup (the same
way `stdlib::register` currently injects record stubs). The
eval loop's Call case checks if `f` is a builtin; if so, evaluate
args and dispatch to a Rust function; otherwise, recurse into
the user-defined body.

### Deferred FFI

`log.info`, `json.encode`, `http.Server.bind`, etc. from the
existing stdlib.rs are type-checkable but not runnable in v0.
Calling them at runtime raises `RuntimeError::NotImplemented`.
This is honest: the tree-walker is not a services runtime.

---

## Error handling

```rust
pub enum RuntimeError {
    Panic(String),                            // explicit panic
    NotMutable(String),
    UndefinedBinding(String),                 // checker bug if this fires
    TypeMismatch { expected: &'static str, actual: &'static str },
    DivisionByZero,
    IndexOutOfBounds(i64),
    KeyNotFound(String),
    LinearUseConsumed(String),                // slot.insert twice
    NotImplemented(&'static str),             // deferred FFI
    Io(std::io::Error),
    Thrown(Value),                            // for `throw` in the future
}
```

The interpreter propagates `Result<Value, RuntimeError>` through
every eval path. `throw` in the AST would evaluate to `Err(Thrown(v))`
but is deferred for v0 (saga paper program sugar).

---

## CLI

```bash
ember-run <file.em> [args...]
```

Does:
1. `fs::read_to_string` the source.
2. Lex (checker's lexer).
3. Parse (checker's parser).
4. Register stdlib + builtins into the Program.
5. Type-check (checker's Checker). Abort on type errors with
   the existing error output.
6. Look for `fn main()` in the program. Bind its result to the
   exit code (`Int` → integer exit; `Unit` → 0; others → 1).
7. Create Evaluator, seed env with stdlib/builtin bindings,
   call main.

Driver pseudocode:

```rust
fn main() {
    let args: Vec<_> = std::env::args().collect();
    let src = fs::read_to_string(&args[1])?;
    let mut program = parser::parse(lexer::tokenize(&src)?)?;
    stdlib::register(&mut program);
    ffi::register_builtins(&mut program);

    let mut checker = Checker::new(program.clone());
    checker.check_program()?;

    let mut ev = Evaluator::new(program);
    ev.env_seed_stdlib();  // push globals like `json`, `log`, etc.
    let main_sig = ev.program.fns.get("main").ok_or(...)?;
    let main_body = ev.program.fn_bodies.get("main").ok_or(...)?;
    let result = ev.call_fn("main", vec![])?;

    let code = match result {
        Value::Int(n) => n as i32,
        Value::Unit   => 0,
        _             => 1,
    };
    std::process::exit(code);
}
```

---

## Testing

The interpreter's test suite is **executing real programs**.
Static unit tests catch nothing important; the interesting
bugs are semantic.

```
interp/tests/
├── run_examples.rs      — drives each .em in tests/programs/
└── programs/
    ├── 01_arithmetic.em          — 2+2=4; expected stdout "4"
    ├── 02_fibonacci.em           — recursive; expected "55" for fib(10)
    ├── 03_inout_basic.em         — var n=0; inc(&n); print n → "1"
    ├── 04_match_sum.em           — Option-like enum
    ├── 05_dict_entry_occupied.em — Rule 2 runtime
    ├── 06_dict_entry_vacant.em   — Rule 2 + Slot.insert
    ├── 07_recursive_inout.em     — descend through Chain (A-fn-recursive)
    ├── 08_string_methods.em      — starts_with, concat
    ├── 09_read_file.em           — reads a fixture, counts lines
    └── 10_mvs_independence.em    — critical test: `let b=a; b.f=5;
                                     print a.f` must NOT print 5
```

Each test declares in a comment its expected stdout. The test
harness runs `ember-run`, captures stdout, diffs. Fail if
either the program rejects at type-check or the stdout differs.

The 10th test is the correctness-of-MVS canary. If it ever
fails, the interpreter's Value representation has regressed
to aliasing.

---

## Sequencing

### Week 1: plumbing
- Workspace conversion, `interp` crate skeleton, empty main.
- Value enum definition (including the Cell revision).
- Env + push/pop scope + bind + lookup.
- Evaluator struct, `eval` dispatch shell with `todo!()` in each arm.

### Week 2: expression evaluation (trivial + moderate)
- IntLit, BoolLit, StringLit, UnitLit, Var, Let (non-inout),
  Seq, If, Not, BinOp, Array, Tuple, RecordLit, Field, Assign.
- Tests 01, 02 pass.

### Week 3: inout, calls, match
- Borrow, Call (with inout param handling), Variant, Match
  (including inout projection on scrutinee).
- Tests 03, 04, 07 pass.

### Week 4: Entry/Slot, stdlib/FFI
- DictEntry, SlotInsert, Match on Entry with Rule 2 runtime.
- Builtins: println, read_line, read_file, args, exit,
  starts_with, int_to_str, str_to_int.
- Tests 05, 06, 08, 09 pass.

### Week 5–6: polish, MVS correctness, self-hosting prep
- Test 10 (MVS independence) passes — this is the critical
  correctness gate.
- Error reporting (file:line on runtime errors).
- Write 2–3 slightly larger playground programs: a JSON-subset
  parser, a small calculator REPL, a lexer-in-Ember (dry run
  of the self-hosting path).

**Exit criterion.** A ~200-line Ember program (e.g. a lexer
for a subset of Ember itself) runs end-to-end. The MVS-
independence test passes. Test suite has ~15 programs covering
every checker rule plus builtins.

---

## Out of scope for v0, revisited

- Actors, async, await, spawn, channels, nurseries.
- `compensate`, `with_timeout`, `retry`.
- `throw` / `try`-propagation (the error type is registered in
  the checker but `throw` evaluation is deferred).
- Variant shorthand `.Variant(args)` — still ambiguous without
  bidirectional typing; the interpreter can refuse at runtime
  or follow the checker's permissive Never fallback. Either is
  fine for v0.
- Closures. The language's closure story isn't defined yet.
- Performance. No inlining, no caching, no bytecode step.

If any of the above turns out to be needed for self-hosting the
compiler, it gets added. Otherwise, it waits for the cranelift
runtime.

---

## What this commits us to

- A ~4–6 week effort producing a binary you can run small
  Ember programs with.
- A crate structure (workspace) that accommodates the cranelift
  path later without rearrangement.
- A runtime semantics (MVS + inout) that we promise the
  compiled backend will match. If the interpreter diverges from
  what the backend eventually does, that's a bug in the slower
  of the two.

## What it does NOT commit us to

- The interpreter is throwaway for performance purposes.
  When cranelift works, the interpreter remains useful as a
  test oracle ("compiled output should match interpreted
  output") and as a fast-iteration dev tool, but it isn't
  what's shipped.
- The FFI surface. Builtins get added as playground programs
  demand. Nothing in the stdlib is locked by the interpreter.

---

## Open questions worth answering before Week 1

Two things to think about during the workspace-conversion phase,
so they don't become a Week-3 refactor:

1. **Do we share the Evaluator with the eventual MIR interpreter
   used in testing the compiled backend?** Probably yes — a
   reference interpreter that runs MIR is a nice oracle for
   cranelift lowering correctness. But that interpreter lives
   later; for now, walking the AST is fine. If we design the
   eval function to be trait-based over an `IrLike` shape, we
   could reuse it. Not worth the complexity for v0. Revisit at
   Phase 2.

2. **Should the interpreter enforce exclusivity independently
   of the checker?** The RefCell borrow/borrow_mut panic is a
   safety net. Should we add explicit exclusivity tracking to
   match the checker's sigma? No — if the checker said the
   program is safe, we trust it. A RefCell panic at runtime
   indicates either a checker bug or an interpreter bug, and
   both are interesting to hit.

---

## Recommendation, in one sentence

**Convert to workspace, write the interpreter per this scope in
4–6 weeks, use it to write one non-trivial Ember program to
confirm the playground works, then evaluate whether the
cranelift path (strategy doc Phase 1) starts next or whether
the interpreter alone is enough for what you want to do with
Ember right now.**
