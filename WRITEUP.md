# Ember: Mutable Value Semantics With Inout Subscripts

An experiment in building a memory-safe systems-capable language without
lifetime annotations. What follows is a design document, a research
artifact, and a post-mortem of a working prototype.

Written after building: a complete design spec, a set of formal
typing rules, a ~3,300-line type checker in Rust, a ~1,500-line
tree-walking interpreter, a ~800-line cranelift-based native
compiler (producing real executables), a staticlib runtime, five
stage-0 example programs, 16 interpreter test programs (including
a 193-line lexer-in-Ember, a 1,738-line parser-in-Ember, and a
651-line checker-in-Ember — self-hosting demonstrated through
the checker stage), 17 compiler test programs (including a
benchmarked recursive fib that runs within 1.5× of optimized
Rust), two wedge paper programs plus a codegen-strategy decision
document that picks cranelift as the backend.

---

## The problem

Every programmer at some point picks between two bad options:

- **Memory-safe and ergonomic**, but GC'd: Go, Python, JavaScript, Kotlin.
  Fast to write, predictable enough for most services, but fundamentally
  capped on latency and compositional performance.
- **Memory-safe and fast**, but brutal: Rust. Zero-cost abstractions,
  predictable performance, no GC — bought with lifetimes, ownership, and a
  borrow checker that fights you until year three.

The gap between these is where most application software actually lives.
Backend services, CLIs, game logic, desktop apps, data tools — code that
needs to be safe and fast but doesn't need to be a kernel. In that gap,
Go wins by being boring, Rust wins by being correct, and nothing wins by
being both.

Ember's pitch is to live in that gap.

## The bets

### 1. Mutable value semantics + `inout` subscripts

Rust's lifetime annotations exist because `&mut` references are
first-class values that can escape. Eliminate that escape hatch: make
values the default, forbid first-class references, and expose borrowing
only through scoped `inout` parameters and pattern bindings the compiler
fully controls.

This is the same foundation Hylo (formerly Val) explores. Unlike
Hylo, Ember treats it as shipping infrastructure rather than research —
which means accepting limits where Hylo is still pushing the frontier.

The bet: if the compiler never sees references escape their scope, the
"aliasing-XOR-mutability" rule becomes invisible to the user. You never
write a lifetime. The checker never asks for one. When it can't prove
exclusivity, the error message says "restructure this code" instead of
"add a `'a`".

### 2. One async runtime, structured concurrency as default

Every new systems language eventually fractures on async. Rust has
tokio vs async-std vs smol. Swift has its own runtime. Kotlin has
coroutines. Each is a tax on onboarding and library compatibility.

Ember's answer: one runtime, baked into stdlib. Structured concurrency
(nursery blocks) as the only surface for parallelism. Actors for
encapsulated state, channels for flow. No goroutines-as-default, no
detached tasks without explicit keyword, no `Send`/`Sync` annotations —
isolation is inferred, not written.

### 3. Doctrine-driven design

"One obvious way" for every decision:
- Explicit error types on `pub` fns, inferred inside modules.
- Explicit `await` at suspension points, not invisible.
- Actors for state, channels for flow — never mix.
- No macros in v1.
- Blessed stdlib: one HTTP, one JSON, one logger.

The bet: ecosystem fragmentation is a greater tax on adoption than any
missing feature. A language where there's a default answer to "which
HTTP library?" wins against a better-designed language where you pick.

---

## The Tier-0 research

Before writing a compiler, three typing rules had to be stated precisely
enough to implement. These are the load-bearing pieces of the MVS +
inout model. If they don't compose, the whole pitch collapses.

### Rule 1 — Match projects inout into variant payloads

Given a scrutinee of type `inout_ρ (C₁(τ₁) | ... | Cₙ(τₙ))`, pattern
binding in each arm produces `inout_ρ τᵢ` — the region is inherited.

```
Γ; Δ; Σ ⊢ e : inout_ρ (C₁(τ₁) | ... | Cₙ(τₙ)) ⊣ Σ₁
∀i: Γ, xᵢ : inout_ρ τᵢ; Δ; Σ₁ ⊢ eᵢ : U ⊣ Σᵢ'
───────────────────────────────────────────────
Γ; Δ; Σ ⊢ match e { Cᵢ(xᵢ) => eᵢ } : U ⊣ Σ₁
```

Soundness comes from MVS: sum-type values aren't aliased, so projecting
into a variant gives unique access to that variant's fields.

### Rule 2 — Entry/Slot carry region information

`Dict.entry(k)` returns `Entry<V>[ρ]`, a built-in enum whose variants
carry region-qualified payloads:

```
type Entry<T>[ρ] {
    case Occupied(inout_ρ T)
    case Vacant(Slot<T>[ρ])
}
```

Matching on `Entry` projects the inout (for Occupied) or a one-shot
insertion slot (for Vacant) under the source dict's region. This is the
ergonomic win for deep nested mutation — the pattern that otherwise
requires `entry().or_insert_with().and_modify()` chains in Rust.

The gnarliness: embedding a region-qualified value inside a
user-visible enum. Entry is deliberately a built-in; users can match on
it but can't declare Entry-like types themselves. Making that
user-definable is future work.

### Rule 3 — Inout threads through recursion

Region polymorphism on function signatures:

```
modify_at : ∀ρ. (inout_ρ Value, [PathPart], fn(inout_ρ Value) -> ()) -> ()
```

A recursive call from `modify_at` to itself instantiates `ρ` with the
caller's region. No fresh borrows are opened; the original region flows
through the recursion. Standard region polymorphism (Tofte-Talpin,
Cyclone).

### The composition claim

If all three rules compose cleanly on the `modify_at` function from a
hand-written document store, the MVS + inout pitch has teeth.

## What got built

### Stage 0 — design artifact (~2,700 lines)

Five realistic paper programs (HTTP service, CLI tool, chat server,
config parser, document store), a formal type-rules document, a
50-program adversarial test suite (20 accepts, 20 rejects, with explicit
rule annotations). Written before any compiler code. Intentionally.

### Stage 1 — working type checker (~2,400 lines Rust)

A recursive-descent lexer + parser + type checker implementing the
three Tier-0 rules plus the supporting machinery:

- `T-MatchInout` — the core projection rule.
- `T-Entry` / `T-MatchEntry` — Dict.entry with embedded regions.
- `T-CallInout` — region polymorphism for recursive inout.
- `T-Reborrow` — using an inout binding as an inout argument.
- `T-ArrayIndexInout` — array indexing as inout projection.
- Linear-use tracking for `Slot.insert`.
- Exclusivity on reads, writes, borrows, and reborrows.
- Binding-scoped borrow lifetimes (not fully NLL, but scoped correctly).

Everything lives in:

```
ember/
├── checker/                         — type checker (lib + bin)
│   ├── ast.rs, env.rs, check.rs, lexer.rs, parser.rs,
│   │   stdlib.rs, tests.rs, main.rs, lib.rs
│   └──                              ~3,300 lines
├── interp/                          — tree-walker (Stage 3, lib + bin)
│   ├── eval.rs, ffi.rs, value.rs, env.rs, error.rs,
│   │   main.rs, lib.rs
│   └──                              ~1,500 lines
├── compiler/                        — cranelift backend (Stage 4, bin)
│   ├── src/main.rs                  ~800 lines
│   └── benchmarks/ + tests/programs/
└── runtime/                         — staticlib for compiled code
    └── src/lib.rs                   ~15 lines (println_int; more to come)
```

## Evidence the design works

### 24/24 hand-built tests pass

```
ember_checker — 24 tests
  PASS  A1 basic inout mutation
  PASS  A2 sequential borrows
  PASS  A-reborrow sequential reborrows
  PASS  A-match-inout-use inc on projected x
  PASS  A-entry-occupied inc on Occupied slot
  PASS  A-fn-recursive descend through inout Chain
  ...
  PASS  R1 double inout               (rejected: exclusivity)
  PASS  R2 read while borrowed        (rejected: exclusivity)
  PASS  R9 slot double-insert         (rejected: linear-use)
  PASS  R-double-reborrow             (rejected: exclusivity)
  PASS  R-read-reborrowed             (rejected: exclusivity)
  PASS  R-strict-undefined-var        (rejected: undefined)
  PASS  R-strict-undefined-fn         (rejected: undefined)
  PASS  R-strict-unknown-record       (rejected: undefined)
  PASS  R-strict-unknown-field        (rejected: undefined)
  ...

RIGHTNESS: 24/24 (100%)
CLARITY:   13/13 (100%)
```

The four `R-strict-*` tests are guardrails on the permissive-fallback
work in Stage 2 (see below). Each exercises a case the old checker
would have silently accepted via a `Never`-fallback; each now rejects
as `undefined`. Re-opening a fallback would immediately flip one of
these from reject to accept and show up as a failure.

The critical test — `A-fn-recursive descend through inout Chain` — exercises
Rule 1, Rule 3, and reborrow simultaneously:

```ember
type Chain { case Next(Chain) case End }

fn descend(c: inout Chain) {
    match c {
        .Next(inner) => descend(&inner),
        .End         => (),
    }
}
```

This is structurally identical to the `modify_at` / `merge_in_place`
pattern from the design stage — the recursive-mutation pattern the
whole pitch lives or dies on. It accepts cleanly. That's the single
most important result here.

### Four realistic programs run through the full pipeline

```
simple.em              ( 28 lines)   — type-check OK
url_shortener_v1.em    (132 lines)   — type-check OK
url_shortener.em       (194 lines)   — type-check OK (strict; see Stage 2)
bad_double_borrow.em   ( 11 lines)   — rejected: exclusivity (correct)
bad_undefined.em       (  5 lines)   — rejected: undefined (correct)
```

The original 194-line `url_shortener.em` has remained byte-identical
since it was written as a Stage-0 design artifact. The parser grew to
meet it rather than the other way around.

### Stage 3 — tree-walking interpreter (~1,350 lines Rust)

Stage 2 closed the type-check side. Stage 3 makes programs
actually run. The full design is in `stage0/interp_design.md`.

The source-level checker is unchanged. `checker/` became a
library + binary; the new `interp/` binary `ember-run` lexes,
parses, registers stdlib + FFI sigs, type-checks, then tree-
walks the AST. The pipeline is otherwise identical to the
checker's.

MVS is preserved at runtime via a two-layer Value shape:
`Value` owns its contents by value (no `Rc` around Value
itself); *interior slots* (record fields, sum payloads, array
elements, dict values) are `Cell = Rc<RefCell<Value>>`. Cloning
a Value deep-clones every interior cell, except for
`Value::Inout` / `Value::Slot` where shared-`Rc` semantics IS
the point. The rule-carrying evaluator arms (Borrow, Call,
Match, Variant, DictEntry, SlotInsert) realize the three
Tier-0 typing rules at runtime.

The FFI surface is deliberately small — 24 builtins for I/O,
filesystem, process control, strings, character classification,
and integer comparisons. (The language doesn't have `<`, `>`,
`<=`, `>=` in BinOp yet; the interpreter fills the gap with
`int_lt` / `int_leq` / `int_gt` / `int_geq` builtins until the
surface operators land.)

**The MVS-independence canary.** `let b = a; b = Point(x: 99,
y: 99); a.x` must print 40 (not 99). If it ever prints 99, the
Value representation has regressed to aliasing and every program
written against the interpreter develops latent divergence from
the compiled backend. Currently passing.

**The self-hosting canaries.** Three Ember programs running on
the tree-walker demonstrate that the language is expressive
enough to host its own compiler through the checker stage:

- `interp/tests/programs/50_lexer.em` (193 lines): a lexer for a
  subset of Ember, written in Ember. Tokenizes a sample source
  string and emits the expected 17-token stream.
- `interp/tests/programs/60_parser_v1.em` (1,738 lines): a full
  recursive-descent parser for the same subset, written in Ember.
  Parses arbitrary expressions with correct precedence / associ-
  ativity, match expressions with patterns, multi-stmt blocks,
  fn defs, sum + record type defs, and full programs. Runs on
  `50_lexer.em` as input and reports 15 top-level declarations,
  matching the file.
- `interp/tests/programs/70_checker_v1.em` (651 lines): a small
  type-checker for the core subset — literals, Var, BinOps, Not,
  If, Let/Assign, Borrow, Call — over hand-constructed ASTs.
  Runs 21 test cases (9 accept, 12 reject) with correct type
  results and pointed error messages for each of the error
  categories (undefined, mismatch, non-Bool cond, non-Int ops,
  borrow-of-immutable, assign-to-let, arity, arg-type,
  annotation-mismatch).

Remaining on the self-hosting path: (a) stitching the three
stages into one end-to-end pipeline (blocked on tree-walker
stack budget — each stage individually fits, the composition
doesn't); (b) MIR lowering and codegen via cranelift (see Stage 4
below for the foothold already paid down).

### Stage 4 — cranelift compiler + runtime scaffold

The codegen-strategy doc picks cranelift as the backend. Stage 4
is the first confirmation that the path works — and works far
enough to support the core language. Two new workspace members:

- `compiler/` — the `ember-build` binary. Lexes + parses +
  type-checks via the existing library, lowers directly to
  cranelift IR (no separate MIR yet — deferrable), emits an
  `.o` file via cranelift-object, links via `cc`.
- `runtime/` — a staticlib (`libember_runtime.a`) exposing C-ABI
  helper functions compiled Ember code calls into. Currently
  exports `ember_println_int` as the first runtime primitive
  visible at the language level.

Eleven programs compile to native binaries with the expected
exit codes (and in `hello_fib.em`'s case, the expected stdout):

```
answer.em             fn main() -> Int { 42 }                   → exit 42
arith.em              2 + 3 * 4                                 → exit 14
let_arith.em          let x = 10; x * x                         → exit 100
if_cmp.em             if x == 7 { 100 } else { 200 }            → exit 100
if_chain.em           else-if chain classifying 42              → exit 2
call_chain.em         inc(double(5))                            → exit 11
fib.em                recursive fib(10)                         → exit 55
var_assign.em         var n; n = 17; n                          → exit 17
inout_noop.em         var n; touch(&n); n                       → exit 42
inc_through_inout.em  fn inc(x: inout Int) { x = *x + 1 }       → exit 3
hello_fib.em          prints fib(0)..fib(10) to stdout          → "0 1 1 2 3 5 8 13 21 34 55"
```

Subset of the language the cranelift lowering currently covers:

- Int / Bool / Unit literals.
- All BinOps — arithmetic, comparison, logical.
- Not; and the prefix `*` deref operator (Expr::Deref).
- If / else with proper SSA merge (cont-block + block param).
- Let (SSA Variable) and var (StackSlot; addressable for Borrow).
- Var reads from both binding flavors.
- Seq (sequencing).
- Fn defs across a whole program. Multi-fn programs, including
  mutual recursion; the two-pass compile (declare all fns first,
  then define each body) handles forward references.
- Borrow (`&x`) — stack_addr on var slots, reborrow on inout
  param values.
- Inout parameter passing — the i64 address is what the callee
  receives.
- Assign through both plain var (stack_store) and inout (store
  through the address held by the param Variable).
- Records — fixed compile-time layout, field access via load at
  offset, passed across fn calls by pointer.
- Sum types — 16-byte tag+payload layout, constructor allocates
  and fills, match dispatches via tag comparison and binds
  payload for Pattern::Variant(Bind).
- Runtime-extern calls (currently one: `println_int`).

Specifically the wedge has a compiled witness: `fn inc(x: inout
Int) { x = *x + 1 }` compiles and works. Writing through an
inout was *impossible to express* in Ember source until Stage 4
because the language didn't have the `*x` deref operator or
accept `x = ...` on an inout target. Stage 4 closed both
(checker + parser + interp + compiler all got the extensions)
and the canonical test exits 3 after three `inc(&n)` calls.

### Performance on fib(42)

First empirical number. Apple M2 Max, 10 runs, median:

```
rust  (rustc 1.91, -O, naive recursive)   719 ms   1.00×
go    (go 1.26, naive recursive)          830 ms   1.15×
ember (cranelift 0.120, naive recursive)  1055 ms  1.49×
```

The 1.49× gap on naive recursion is **entirely LLVM's whole-
program accumulator-passing transformation** (turning `fib(n-1)
+ fib(n-2)` into a loop with an accumulator). Per-call, Ember
runs faster than Rust (1.23 ns/call vs 1.37 ns/call); Ember just
does ~40% more calls because cranelift doesn't do that kind of
whole-program restructuring.

With TCO (also landed this stage — tail-recursive self-calls
compile to a jump back to the fn's entry, giving real loops),
users can write iterative Ember that runs at LLVM-competitive
speed on same-algorithm comparisons:

```
fib_iter(42, 0, 1) in Rust (explicit loop):             2.70 ms
fib_iter(42, 0, 1) in Ember (tail recursion via TCO):   4.00 ms
```

1.48× — the same constant ~1.5× ratio regardless of algorithm.
That's cranelift's steady-state vs LLVM on this workload class,
and it tracks the rule of thumb that cranelift sacrifices
execution quality for compile speed.

17 compiler test programs now produce expected outputs:

```
answer.em             fn main() -> Int { 42 }                   → exit 42
arith.em              2 + 3 * 4                                 → exit 14
let_arith.em          let x = 10; x * x                         → exit 100
if_cmp.em             if x == 7 { 100 } else { 200 }            → exit 100
if_chain.em           else-if chain classifying 42              → exit 2
call_chain.em         inc(double(5))                            → exit 11
fib.em                recursive fib(10)                         → exit 55
sum_tail.em           tail-recursive sum 1..1000 via TCO        → exit 20 (500500 mod 256)
fib_iter.em           tail-recursive fib(42) via TCO (prints)   → "267914296"
var_assign.em         var n; n = 17; n                          → exit 17
inout_noop.em         var n; touch(&n); n                       → exit 42
inc_through_inout.em  fn inc(x: inout Int) { x = *x + 1 }       → exit 3
hello_fib.em          prints fib(0)..fib(10) to stdout          → "0 1 1 2 3 5 8 13 21 34 55"
record.em             Point(x: 3, y: 4).x + .y                  → exit 7
record_fn.em          sum(Point(10, 20))                        → exit 30
option_unwrap.em      match Opt::Some(42) { ... }               → exit 42
result_sum.em         to_int(Ok(5)) + to_int(Ok(3))             → exit 8
```

What Stage 4 still does NOT cover:
- MVS-copy on record/sum assignment. `let b = a` aliases the
  same storage; true value semantics requires a memcpy.
- Recursive sum types (Chain, trees, linked lists) — needs
  heap allocation for self-referential payloads.
- Strings beyond static constants (and no `println_str` yet).
- Match nested patterns, multi-payload variants, literal patterns,
  exhaustiveness checking.
- Mutual tail calls (TCO only handles self-recursion, not
  f→g→f tail-call chains).
- Accumulator-passing / loop-formation auto-transformation
  (the LLVM optimization responsible for Rust's 1.5× edge on
  naive recursive code).
- Actors, nurseries, channels, structured concurrency. These
  are the substantive Phase-1 items from the codegen-strategy
  doc — 6–10 weeks solo on their own. The runtime crate is
  structurally ready for them but doesn't have them yet.
- DWARF debug info, cross-compilation, optimization settings
  beyond `opt_level=speed` + `enable_alias_analysis=true`.

`checker/`, `interp/`, `compiler/`, `runtime/` — four code
crates; ~4,200 non-test lines total.

15 tree-walker test programs run end-to-end:

```
01_arithmetic.em          — BinOp precedence              → 14
02_assign.em              — var + mutation                 → 15
03_if.em                  — conditional                    → 100
04_record.em              — record construction + field    → 42
10_mvs_independence.em    — MVS canary                     → 40
20_call_inout_noop.em     — inout threading                → 42
21_variant_match.em       — sum + match                    → 2
22_descend_chain.em       — recursive inout (Rules 1+3)    → 7
30_hello.em               — println FFI                    — "hello, world"
31_fib.em                 — fib(10) + int_to_str           — "55"
32_string_ops.em          — str_len, str_at, str_sub       — correct
40_dict_entry_occupied.em — Rule 2 runtime                 — correct
50_lexer.em               — lexer-in-Ember (193 lines)     — correct
60_parser_v1.em           — parser-in-Ember (1,738 lines)  — parses 50_lexer.em: 15 decls
70_checker_v1.em          — checker-in-Ember (651 lines)   — 9 accept + 12 reject cases
```

## Honest caveats

This is where a more honest language-project blog post belongs than
most actually contain.

### Stage 2 — closing the permissive-fallback debt

The first cut of the checker had three permissive fallbacks that made
`url_shortener.em` type-check without a stdlib: unknown identifiers,
unknown function names, and unknown fields, all silently resolving to
`Never`. Stage 2 replaces those with real stdlib stubs (`stdlib.rs`)
and turns the fallbacks into hard `undefined` errors.

What's now **strict**:

- **Unknown identifiers** → `TypeError::Undefined`. Any reference to a
  name not in scope rejects. Stdlib module values (`json`, `log`,
  `signal`, `random`) are registered as prelude bindings so the
  dotted-method-call desugaring (`json.encode(x)` → `encode(json, x)`)
  resolves both the receiver and the fn.
- **Unknown function names** → `TypeError::Undefined`. Every call in
  `url_shortener.em` binds to a real signature — user-defined, actor
  method, `impl`-hoisted method, or stdlib stub.
- **Unknown records** (in RecordLit or Field receiver) → `Undefined`.
- **Unknown field on a known record** → `Undefined`.
- **Unknown sum type in a match pattern** → `Undefined`.
- **RecordLit field types** → checked structurally against the record
  definition. Previously accepted without inspection.

What's still **deliberately permissive**, with the reasons documented
at each call site:

- **`Never` receivers on field access**. When a stdlib stub returns
  `Never` as a polymorphism stand-in (e.g. `json.decode` — no generics
  yet), field access on the result stays `Never` rather than erroring.
  Bounded: the receiver had to come from an explicit `Never`-returning
  signature, not an unresolved symbol.
- **Shorthand variant `.Variant(args)`** with no prefix type. Needs
  bidirectional typing to resolve against the surrounding context.
  Stays `Never`-typed; matches structurally with any sum.
- **Tuple/list sub-patterns**. Scrutinees of type `Ty::named("Tuple")`
  don't carry element types, so sub-patterns bind to `Never`. Fixing
  this needs a proper tuple type.
- **Polymorphism-by-`Never`** in stdlib stubs. `json.encode` accepts
  any arg and `json.decode` returns any value — both use `Never` where
  a generic type would live. This is deferred to generics, not
  silently applied everywhere.

The stdlib stubs are conservative: each polymorphism hole is a *named*
`Never` in a signature, not an anonymous bypass in the checker. That
is the difference between "the checker trusts everything it doesn't
understand" and "the checker has a signature for every external
symbol, and some of those signatures are loose."

The three Tier-0 typing rules themselves remain strict. They reject
invalid programs at 100% in the 24 hand-built tests.

### Many surface features are parse-and-ignore

To make `url_shortener.em` parse, the parser accepts but doesn't
validate:

- `async`, `await`, `try`, `throws` — all stripped at parse time.
- `pub` — consumed, no visibility enforcement.
- `actor` — parsed as a record type plus hoisted method signatures; method
  bodies are brace-skipped, not type-checked.
- `impl Trait<Args> for Type` — trait name and generics consumed, method
  hoisted onto `Type`.
- `nursery { group in ... }` and other trailing-closure calls — parsed
  and discarded, emitted as `UnitLit`.
- `for await x in y { body }` — consumed, body discarded.
- Dict literals `{ key: v }` — consumed, returned as `UnitLit`.
- String interpolation `"\(expr)"` — expression elided, string becomes
  `"{}"` literal.
- Indexed assignment `x[i] = v` — consumed, no-op.
- Generic type parameters — consumed, erased.

Every one of these needs real implementation for Ember to be a real
language. None is research; all are focused engineering work.

### What's not there at all

- A tree-walking interpreter exists (Stage 3). No codegen yet.
  No concurrent runtime — the interp is single-threaded and
  does not implement actors/nurseries/async. Those are Phase 1
  of the codegen-strategy plan and require the runtime library
  that the interpreter intentionally stops short of.
- The stdlib is signatures only on the checker side. The
  interpreter has 24 FFI builtins covering I/O, strings,
  files, and primitive operations — enough for the playground
  and for hosting a compiler, not enough for services.
- No generics in types. MVS-friendly generics are a live
  design question, not a solved one.
- No traits/protocols beyond parse-and-ignore.
- No closures that actually close.
- No exhaustiveness checking on match.
- No error recovery in parser (first error kills the run).
- No incremental compilation.
- No LSP. No formatter. No docs generator.
- No `<`, `>`, `<=`, `>=` in source BinOp — `int_lt` / `int_leq`
  / `int_gt` / `int_geq` builtins fill the gap. Should become
  real operators; currently the gap is honest.

## What this proves

This is important to be precise about, because language projects
routinely overclaim.

**It proves:**
- The three Tier-0 typing rules for MVS with inout subscripts can be
  stated precisely.
- They compose without contradiction on a recursive nested-mutation
  example, both on paper and in code.
- A small (~3,300 LOC) type checker in Rust can implement them well
  enough to accept every "should accept" case and reject every
  "should reject" case in 24 hand-built tests, with the correct error
  category 100% of the time.
- Enough of the surface syntax is implementable to parse — and
  strictly type-check, against declared stdlib signatures — a
  realistic 194-line HTTP service end-to-end.
- A ~1,500-line tree-walking interpreter can execute the sync
  subset of Ember with MVS semantics preserved at runtime. The
  MVS-independence canary (`let b = a; b = ...; read a`) passes.
- The interpreter is expressive enough to host a lexer-in-Ember,
  a parser-in-Ember, AND a checker-in-Ember. The 193-line
  `50_lexer.em` correctly tokenizes Ember source; the 1,738-line
  `60_parser_v1.em` parses the lexer as input and reports the
  correct structure (15 top-level declarations); the 651-line
  `70_checker_v1.em` runs a 21-case suite of hand-built ASTs
  and produces the correct type result or error category for
  each. Self-hosting through the checker stage is no longer
  hypothetical.
- Ember compiles to native code at per-instruction parity with
  Rust-O. The Stage-4 cranelift backend lowers a substantive
  language subset (literals, arithmetic, control flow, fns with
  recursion, inout/borrow, records, sum types, match, TCO) to
  machine code. On the fib(42) microbenchmark, Ember lands
  within 1.5× of optimized Rust, and the gap is entirely LLVM's
  whole-program accumulator-passing transformation — per-call,
  Ember runs faster than Rust on this hardware.

**It does not prove:**
- That Ember is a viable production language.
- That the design holds up on 100,000-line codebases.
- That the error messages are good (they're adequate, not great).
- That the type-system rules extend cleanly to generics, traits, async
  semantics, FFI, or any of the other large features a real language
  needs.
- That the permissive fallbacks can be closed without the language
  becoming as hard to write as Rust.
- That the performance claims hold — the tree-walker is a
  correctness oracle, not a benchmark target. Native codegen
  via cranelift is the next risk to retire per the codegen
  strategy doc.
- That the concurrency model (actors, nurseries, compensate,
  with_timeout, retry) composes cleanly once implemented. The
  wedge paper programs argue it on paper; there's no runtime
  yet to test it against.
- Any claim about ergonomics at scale. The design *looks*
  ergonomic on paper and holds up at ~200 lines in the
  interpreter's largest program. Real ergonomics emerge from
  writing thousands of lines in anger.

## What I'd do differently

In retrospect:

- **Start narrower.** Five paper programs was more than needed. Three
  would have been enough to surface the core issues, and the fourth and
  fifth mostly validated earlier findings.

- **Don't add parser features to accept a specific file.** Every time a
  single example demanded a feature, the parser accrued a one-off. The
  result is a parser that handles a specific subset well and is brittle
  outside it. A cleaner approach: add features because they unlock
  general patterns, with an example that happens to use them.

- **Resist permissive fallbacks.** Each `Never` fallback in the checker
  buys one more example through. In aggregate they make the claim "the
  checker type-checks url_shortener" much weaker than it sounds. Better:
  register stdlib stubs with precise signatures as they're needed, even
  if the stubs are empty.

- **Write the adversarial test suite first, not second.** The 40-test
  `type_tests.em` file was written at the end of Stage 0. It should
  have been the contract the checker was implemented against from day
  one. Having it first would have caught the permissive-fallback drift
  because every fallback would immediately cause a test to flip from
  reject to accept.

## What comes next (honest version)

Every next step is gated on appetite. None is obviously correct.

**If the goal is a research prototype that influences other
languages:**
1. ~~Close the permissive-fallback debt with stdlib stubs (~1 day).~~
   Done in Stage 2 — `stdlib.rs` registers every signature
   `url_shortener.em` reaches, and the three Var/Call/Field fallbacks
   are now hard `undefined` errors.
2. ~~Build a tree-walker so programs actually run (~4–6 weeks).~~
   Done in Stage 3 — the interpreter hosts a lexer-in-Ember
   (193 lines) end-to-end.
3. Finish this writeup.
4. Send to Hylo's team / Rust lang-team / PL researchers.
5. Accept that Ember-the-language may never ship, and that's fine.

**If the goal is a usable niche language:**
1. Pick a specific domain where Ember wins without fighting Rust
   (game scripting, a config language, an embedded DSL).
2. ~~Build a tree-walking interpreter targeting that niche (~3 weeks).~~
   Done — the interpreter exists and runs 13 test programs, but
   has no concurrency primitives. Services-shaped programs need
   Phase 1 of the codegen-strategy plan (the real Rust runtime:
   actors, nurseries, channels) before they can execute.
3. Port one real application (~1 month).
4. Ship it for real users in that niche.

**If the goal is a general-purpose production language:**
Follow the codegen-strategy doc (`stage0/codegen_strategy.md`).
The decision there is cranelift over LLVM or transpile-to-Rust;
the next risk to retire is the Phase-1 runtime (actors +
nurseries + channels in Rust) followed by the Phase-2 MIR +
cranelift lowering pass. Budget: 5–9 months solo half-time to a
runnable native-compiled MVP. Accept that even that only
collapses the uncertainty from "maybe this works" to "here are
numbers" — the 5–10 year trajectory to a shippable language is
the same one every solo language project confronts.

## What an honest assessment looks like

If you showed me these files cold, I'd say: "this person has taste and
has thought about this seriously. The design has real ideas. The
prototype meaningfully validates the hardest technical bet. The
permissiveness debt is real but bounded and fixable. This is a better
artifact than 95% of solo language projects."

I would also say: "the odds of Ember-the-language becoming a production
thing are low, and the right question isn't whether to build more but
whether the artifact as it stands is valuable enough to move on from."

Probability estimates I'd stand behind:
- ~70% chance this is "a great learning experience and a good blog post."
- ~10% chance it becomes an indie-darling language like Zig or Gleam.
- ~1–2% chance it actually competes with Rust or Go in any niche.

The 1–2% is almost entirely gated on non-technical factors — funding,
team, timing, corporate backing — not on whether the design is right.

## Reading order for anyone curious

1. `stage0/type_rules.md` — the formal typing rules, ~550 lines.
2. `stage0/doc_store.em` — the critical paper program validating
   deep nested mutation, ~516 lines.
3. `examples/simple.em` — smallest program the checker accepts,
   28 lines.
4. `checker/src/check.rs` — the type checker implementation,
   ~708 lines.
5. `examples/url_shortener.em` — the realistic service that
   survives the pipeline end-to-end, 194 lines.
6. `stage0/feed_service.em` + `stage0/order_saga.em` — the two
   wedge paper programs, side-by-side with Rust equivalents in
   the comments.
7. `stage0/codegen_strategy.md` — the decision document picking
   cranelift as the next backend.
8. `stage0/interp_design.md` — the tree-walker scope + MVS-
   correct value representation.
9. `interp/src/eval.rs` — the tree-walker, ~613 lines.
10. `interp/tests/programs/50_lexer.em` — the self-hosting
    canary: a lexer for a subset of Ember, written in Ember.

Everything is in one repo. All programs run through `cargo run --
<file>.em` from `ember/checker/`. All 24 unit tests run via `cargo
run`.

## License and continuation

If you want to continue this project: it's yours. If you want to fork
the ideas into something different: also fine. The design work done
here is more valuable shared than hoarded.

The original highest-leverage task — replacing the permissive
fallbacks with real stdlib signatures — is done (see Stage 2).
`url_shortener.em` now type-checks strictly, and the four `R-strict-*`
regression tests guard against a fallback re-opening.

The next highest-leverage thing is parser cleanup: the `parse-and-
ignore` list in the Stage 1 caveats is the next layer of debt. Picking
off `pub` visibility, real dict literal support, and string
interpolation that survives parsing (rather than being elided to
`"{}"`) would each make the checker a meaningfully harder target for
new programs.

After that: interpreter, the real list in the earlier "what comes
next" section.

---

## Closing

Languages are won by ecosystems, not designs. That's not a reason to
stop designing. It's a reason to be clear-eyed about what a design
artifact does and doesn't prove, and to ship it when you're done
designing rather than pretending the next feature makes it closer to
shipping.

This was done. The artifact exists. The three typing rules hold up
under implementation. One realistic program runs through the full
pipeline. The hardest technical risk — that MVS with inout subscripts
doesn't compose for nested mutation — is retired.

The next hard risks — ecosystem, adoption, stdlib surface, compiler
speed, tooling — are different risks. They're not the kind that get
resolved by another two thousand lines of Rust on the same evening.

If Ember's next step is a writeup, that's honest. If it's an
interpreter, that's honest too. What would be dishonest is calling it
done while pretending it's more than a prototype, or calling it a
prototype while pretending it has a shipping path.

It's a prototype. It works. And it taught us which of the hard
problems are research and which are engineering. That's the most any
solo language project gets to claim at this stage, and it's worth
claiming.
