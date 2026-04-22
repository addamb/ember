# Codegen strategy

Stage-0 design document. Decides which backend Ember's compiler
generates code for, in what order, under what time budget. The
decision that follows gates every subsequent choice in the project:
what the runtime looks like, what performance is realistic, what
the first shippable milestone is, and how far off that milestone is.

This document is paper. It does not commit code. It commits to a
direction.

---

## What codegen must actually do

Before choosing a backend, enumerate what any backend has to
produce. Ember's source language imposes requirements that are
mostly orthogonal to which backend you pick.

### The must-haves, ranked by difficulty

1. **MVS memory model.** Values are moved or copied by default; no
   boxing unless the type is explicitly heap-allocated (sum variants
   with large payloads, actors, strings, collections). The compiler
   picks move vs. copy based on escape analysis and type size. Copy
   elision must be aggressive — a service that moves a 64-byte
   request value on every stack frame is fine; a service that
   copies it is not.

2. **Inout lowering.** Inout parameters become non-aliasing
   pointers under the hood, with lifetime bounded by the call
   scope. The typechecker already proves exclusivity. Codegen
   lowers `inout T` to a `&mut T`-shaped pointer without generating
   any user-visible lifetime apparatus. This is simpler than Rust's
   `&mut T` because there are no caller-side lifetime obligations
   to encode — the exclusivity proof stays inside the compiler.

3. **Actor runtime.** Each actor is:
   - A state block (record).
   - A mailbox (bounded or unbounded FIFO of message values).
   - A task that dequeues messages and dispatches to handlers.
   Calling `await actor.method(args)` enqueues a message and
   suspends until the reply arrives. This is Erlang/Akka/Pony
   shape — proven, but requires a scheduler.

4. **Structured concurrency (nurseries).** A nursery is a scope
   that owns a dynamic set of child tasks. On scope exit, the
   nursery blocks until every child finishes. On cancellation, the
   nursery cancels all children and awaits their cleanup. This is
   Trio/Swift TaskGroup shape — the runtime has to support task
   cancellation that propagates cooperatively through `.await`
   points.

5. **Compensate / with_timeout / retry.** The saga paper program's
   invented primitives. These lower to runtime calls that register
   unwind actions, race timers against a future, or loop with
   backoff. They are orthogonal to which backend generates the
   machine code — they're runtime-library problems.

6. **No tracing GC, no Arc-everywhere.** The user's hard
   constraint. Heap-allocated values need a lifetime discipline:
   reference counting for shared values (actor handles, strings,
   collections), ownership for unshared values (records moved
   through the stack). Picking the discipline per-type is the
   compiler's job.

7. **Async runtime.** One, blessed. Work-stealing scheduler on a
   fixed thread pool (tokio shape) or M:N goroutine-style (Go
   shape). The choice here interacts with the actor runtime but
   is not forced by backend choice.

8. **Exception / throws propagation.** Typed errors as `Result<T,
   E>`-shaped returns, with unwinding for `compensate` blocks.
   Needs stable ABI for the error type across fn boundaries.

9. **String / array / dict implementations.** Stdlib-defined, but
   the compiler knows their layouts for optimization.

### What's orthogonal to backend choice

Items 3, 4, 5, 6, 7, 9 are **runtime-library problems**, not
backend problems. They get written in whatever language the
runtime is written in (realistically: Rust), and the generated
code calls into them. Switching backends does not meaningfully
change them.

Items 1, 2, 8 are **codegen problems** — they live in the lowering
pass from Ember MIR to backend IR. These do depend on backend
choice, but less than you'd expect: MVS copy/move semantics are
mostly lowered at the MIR level, not at the backend level.

**Implication.** The backend choice affects roughly 30% of the
compiler work. The other 70% — runtime, scheduler, stdlib, MIR —
is the same regardless. Picking a backend is picking how long the
last 30% takes.

---

## The three options

### A. LLVM

**What you get.**
- Highest performance ceiling. Parity with Rust/C++ is realistic.
- Mature optimization passes: inlining, vectorization, tail
  calls, escape analysis, devirtualization.
- Every target platform for free once the IR is right.
- Tooling: DWARF debuggers, sanitizers, profilers.
- Swift, Rust, Julia, Pony, Zig all use LLVM in production. The
  path is well-trodden.

**What it costs.**
- LLVM's API is C++-native. The Rust bindings (`inkwell`,
  `llvm-sys`) are thin wrappers; idioms are still C++.
- LLVM version churn is real — major releases break API roughly
  annually. A solo project maintains this indefinitely.
- The MIR → LLVM IR lowering is substantial. Aggregate layout,
  exception-handling metadata, debug info — each is its own
  multi-week project.
- Bootstrap: you ship a pre-built compiler because LLVM is a C++
  dependency. Users need a prebuilt binary or they need a C++
  toolchain.
- Debug-info correctness is a moving target; if you don't emit
  DWARF carefully, stack traces are useless.

**Honest time estimate (solo).**
- 6–12 months to a working MVP that runs `url_shortener.em`.
- 18–36 months to performance parity with Rust.
- 3–5 years to a polished product.

**When to pick this.** If Ember is a multi-year project you are
certain to continue. If you accept that the first 6 months produce
no user-visible artifact. If performance parity with Rust is a
hard line, not an aspiration.

---

### B. Cranelift

**What you get.**
- Rust-native API. No C++ dependency. You `cargo add cranelift`
  and you're compiling.
- Simpler IR than LLVM (SSA, untyped, function-level). Faster to
  learn, faster to target.
- JIT-capable. You can run Ember programs during development
  without an AOT link step. This compresses the feedback loop
  from minutes to seconds.
- Proven in Wasmtime (which is a commercial-grade WASM runtime).
- Active development by bytecodealliance.

**What it costs.**
- Weaker optimizations than LLVM. Inlining is basic; no
  vectorization; no link-time optimization. Expect 1.5–3× slower
  code than equivalent LLVM output on tight loops.
- AOT support exists (`cranelift-object`) but is less mature than
  LLVM's; cross-compilation is limited.
- Smaller community. Fewer examples, fewer people to ask.
- If you later need LLVM-grade performance, you are writing a
  second backend.
- Debug info emission is basic.

**Honest time estimate (solo).**
- 3–6 months to a working MVP that runs `url_shortener.em`.
- 9–15 months to a language that runs the two wedge programs
  end-to-end with acceptable performance.
- Performance target: plausibly faster than Go on equivalent
  workloads; slower than Rust by a clear margin.

**When to pick this.** If you want running code in months, not
years. If "competitive with Go" is an acceptable first bar. If you
are comfortable eventually adding LLVM as a release backend while
keeping cranelift as the debug backend.

---

### C. Transpile to Rust

**What you get.**
- Zero backend work. `rustc` does the codegen.
- Rust's performance for free. LLVM optimizations inherited.
- Tokio for free as the async runtime.
- Cargo / crates.io for free as the ecosystem.
- Fastest path from "typechecker" to "running code" — weeks, not
  months.

**What it costs — and this is where the path fails.**

1. **Inout → `&mut T` lifetime inference.** Ember has no
   user-visible lifetimes. Rust requires explicit lifetime
   parameters on functions that return or store references.
   Translating Ember's binding-scoped inout to Rust's
   borrow-scoped `&mut` means reconstructing lifetime annotations
   from scratch at code-generation time. **This is roughly as
   hard as implementing Rust's borrow checker** — you're running
   it in reverse, inserting the `'a`s that satisfy Rust's
   requirements based on what your exclusivity analysis already
   proved. You have not saved the work; you have hidden it behind
   a code generator.

2. **The wedge claim is partially refuted at the runtime level.**
   The wedge claims: "values don't alias, so there is nothing to
   lock." A transpile-to-Rust implementation of an actor must
   generate either `Arc<Mutex<State>>` or `mpsc::Sender<Msg>` +
   spawn — i.e., the exact paperwork the wedge says doesn't
   exist. If the pitch is read as "user code has no paperwork,"
   the wedge survives. If it's read as "the runtime architecture
   has no paperwork" (which the feed_service footer literally
   says), the wedge dies the moment someone opens the generated
   Rust.

3. **Async Drop.** `compensate { }` needs async unwind. Rust has
   none. The transpiler generates hand-written error ladders for
   every compensate block — which is exactly the boilerplate the
   saga paper program says Ember eliminates.

4. **Nurseries → tokio::spawn + JoinHandle tracking.** Same
   problem. The "structural cancellation" claim becomes "the
   transpiler writes the cancellation bookkeeping for you," which
   is a real thing but not the same claim.

5. **No-GC promise.** Ember's refcount + ownership model doesn't
   map cleanly to Rust's ownership. The transpiler ends up
   emitting `Rc<T>` / `Arc<T>` liberally to satisfy Rust's borrow
   checker, which defeats the zero-cost story. You can be more
   precise, but each precision gain is implementation work that
   the other backends don't require.

**Honest time estimate (solo).**
- 1–3 months to a working but ugly prototype that runs small
  programs and whose generated code is embarrassing.
- 6–12 months to a transpiler whose output doesn't contradict
  the wedge claims — and by that point you've reimplemented
  most of a real backend's work, just in a different form.

**When to pick this.** Almost never, for this project. Transpile
is the right choice for DSLs or glue languages with simple
semantics. Ember's whole pitch depends on MVS + inout + actors
lowering to non-Rust runtime architecture. You can't transpile
your way into that.

---

## Recommendation: Cranelift

Cranelift is the right call, and it is not a close one.

**Why cranelift beats LLVM for this project shape.**

- LLVM's advantage is performance ceiling. For a solo, pre-PMF
  language, performance ceiling is a second-order concern. "Does
  any code run? Does the wedge hold up in benchmarks?" is the
  first-order concern, and you reach it faster with cranelift.
- The 30% of compiler work that depends on backend choice is
  smaller and simpler in cranelift. You iterate on the 70% of
  work that's identical either way, which is where the interesting
  design questions live.
- If you need LLVM later, you add it. Two backends is more work
  than one, but less work than doing LLVM first and writing no
  working code for a year.

**Why cranelift beats transpile-to-Rust for this project shape.**

- Transpile looks like a shortcut and is not. The inout→`&mut`
  lifetime inference problem alone is most of a backend's work
  in disguise.
- The wedge claim structurally does not survive transpilation.
  You would be shipping a language whose implementation contradicts
  its own design document. That is a fatal credibility problem for
  a language that pitches on concurrency correctness.

**Why cranelift in particular, among non-LLVM options.**

- Cranelift is the only serious option. `libgccjit` is older and
  less active. Custom backend emission (direct x86/ARM) is
  prohibitive. WASM is a target, not a backend. Cranelift is the
  answer by elimination among paths that don't lead back to LLVM
  or transpile.

**What cranelift commits you to.**

- Writing MIR → Cranelift IR in Rust. Estimated 1,500–3,000
  lines for the MVP.
- Writing the runtime (scheduler, actors, nurseries, channels,
  refcount, stdlib collections) in Rust. Estimated 3,000–8,000
  lines for the MVP. This is the real work.
- Accepting that release performance is 1.5–3× slower than
  equivalent Rust output until you add LLVM.
- Accepting that cross-compilation is limited initially.

**What cranelift does NOT commit you to.**

- Giving up LLVM forever. Adding LLVM later is a well-bounded
  project (porting the MIR lowering to a different backend; the
  runtime and stdlib are reused). Swift, Rust, and Zig have all
  maintained multiple backends at various points.
- Committing to a final architecture for the runtime. The
  scheduler can be replaced. The actor model can be tuned. The
  cranelift lowering is the thinnest layer.

---

## What's still undecided, and why it matters

Picking cranelift closes the backend question. Several questions
that interact with codegen remain open, and should be resolved
before writing the first lowering pass.

### Runtime architecture

**The question.** Tokio-shape (fixed thread pool, work-stealing
scheduler, futures are the scheduling unit) or Go-shape (M:N,
stackful goroutines)?

**Why it matters.** Ember's actors + nurseries + `with_timeout`
+ `retry` compose very differently depending on whether tasks
are stackful (cheap `.await`, no function-coloring, but larger
memory per task) or stackless (small per-task memory, but every
`.await` touches the state machine lowering).

**Default recommendation, pending investigation.** Start with
tokio-shape because the Rust async story is well-understood and
reusable. Revisit if the stackless state-machine lowering
interacts badly with `compensate` semantics.

### Memory management

**The question.** Refcount (Arc-like) for every heap value, or
ownership-by-default with explicit sharing?

**Why it matters.** Refcount is predictable, no pauses, but has
atomic-op cost on every copy. Ownership matches MVS better (values
don't alias, values are moved) but requires move-only types for
actor handles, which breaks "actor handles are copyable values."

**Default recommendation.** Ownership-by-default for records and
small values; refcount for actor handles, strings, and
collections. Actor handles specifically are `Arc<ActorRef>` under
the hood, but user code sees them as values. The "you can copy an
actor handle" ergonomic lives on top of the atomic refcount.

### Actor scheduling

**The question.** One actor per OS task, or actors multiplexed
onto a pool?

**Why it matters.** Per-task gives simple semantics but doesn't
scale to 10k+ actors. Multiplexing scales but needs careful
integration with the async runtime so that a blocked actor
doesn't block its pool mate.

**Default recommendation.** Multiplexed on the async runtime's
thread pool. An actor is a task that runs a loop reading from
its mailbox. Handling a message is an `async fn` call — if it
yields, the actor is descheduled and another actor on the same
thread runs. This is how Akka works.

### FFI

**The question.** How do you call C / Rust libraries from Ember?

**Why it matters.** The stdlib has to talk to the OS. HTTP,
JSON, time, files — all need FFI. How the FFI layer interacts
with MVS (C pointers don't participate in exclusivity) is a
design question, not an implementation one.

**Default recommendation.** Defer. FFI can be entirely inside the
stdlib's Rust code initially; user code doesn't see it. If/when
users need FFI, design then.

---

## Proposed sequencing

### Phase 0: Resolve open design questions (2–3 weeks)

- Pick runtime architecture (tokio-shape vs Go-shape). One doc.
- Pick memory management policy. One doc.
- Write the MIR specification. One doc, ~500 lines.
- Resolve D1/D2/D3 from `order_saga.em` by designing the
  lowering for `compensate`, `with_timeout`, `retry`. One doc.

Deliverable: four stage-1 design docs, no code.

Exit criterion: you can describe, in prose, how `run_order_saga`
lowers step-by-step to MIR and then to a runtime call graph.

### Phase 1: Runtime scaffold (6–10 weeks)

- Write the runtime in Rust. Scheduler, actor mailboxes,
  nursery/scope, channels, compensate-unwind mechanism,
  stdlib collection types.
- Runtime is written to be called from machine code that doesn't
  yet exist. You write the runtime's tests in Rust.
- Bootstrap the async primitives on tokio initially. Replace
  later if needed.

Deliverable: a crate, `ember-runtime`, that passes unit tests
for all the semantics the wedge programs use.

Exit criterion: a hand-written Rust program using only the
runtime primitives faithfully implements `feed_service.em`'s
behavior. If it doesn't, the runtime is wrong.

### Phase 2: MIR + cranelift lowering (8–14 weeks)

- Extend `check.rs` to emit MIR instead of just type-checking.
  MIR is the language-internal IR: typed, exclusivity-annotated,
  still referring to Ember names.
- Write the MIR → Cranelift IR lowering. Generate calls into
  `ember-runtime` for actors, nurseries, compensate, etc.
- Build a driver: `ember build file.em` produces a native binary
  that links against `ember-runtime`.

Deliverable: `url_shortener.em` compiles and runs end-to-end.

Exit criterion: running the binary and sending HTTP requests
produces the expected behavior. Benchmarks against an
equivalent Rust+tokio version.

### Phase 3: Validate the wedge (4–8 weeks)

- Compile and run both wedge programs.
- Benchmark vs Rust and Go equivalents. Record the numbers.
- Fix the semantic holes you find. Revise the wedge writeup
  with real numbers.
- Publish.

Deliverable: a blog post with running benchmarks. A GitHub repo
where someone can `cargo install ember-cli` and compile a program.

Exit criterion: someone outside the project has compiled and
run a non-trivial Ember program.

### Total budget

20–35 weeks of focused work. Solo, that's 5–9 months at
half-time, or 10–18 months at quarter-time. Either is a real
commitment. Plan accordingly.

---

## What this commits you to

- A scope: you are building a language runtime, not just a
  compiler. The runtime is more code than the compiler.
- A performance posture: slower than Rust at first, faster than
  Go at first, closing on Rust over time as LLVM gets added.
- A release model: open-source, unix-first, cross-compilation
  limited initially.
- A feedback loop: every wedge claim gets tested against a
  running benchmark, not a paper program.

## What this does NOT commit you to

- Shipping. Phase 3 can produce a failure: the wedge doesn't
  hold up, or cranelift performance is worse than Go on this
  workload, or the design pressure resolutions don't compose.
  In that case, you've spent 5–9 months discovering that before
  investing years. That is a good outcome, not a failure.
- The language spec. Everything in Stage-0 is still revisable.
  If cranelift lowering surfaces a design hole, the source
  language changes.

## The honest read on timing

Solo language projects that ship take 5–10 years (Zig, Gleam,
Nim). This strategy produces a *runnable MVP* in 5–9 months.
That's the floor. The ceiling — a language someone shipping a
production service would take seriously — is the same 5–10
year window that every solo language project confronts.

The value of Phase 3 specifically is that it collapses the
uncertainty from "maybe this works" to "here are numbers." That
is the credibility unlock. Everything before codegen is argument;
Phase 3 is the first evidence.

---

## Recommendation, in one sentence

**Pick cranelift. Spend two to three weeks on Phase 0 design
resolution. Spend six to ten weeks on Phase 1 runtime. Spend
eight to fourteen weeks on Phase 2 backend. Ship the first
running program, publish the numbers, then decide whether
Ember is the thing you spend the next three years on.**
