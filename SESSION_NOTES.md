# Session notes — LLVM backend landed

Pickup notes from the 2026-04-24/25 session. Three commits on `main`,
tree clean.

```
c511be2 bench: README — LLVM-backend column; fib42 now 0.97× Rust, sum_loop 1.01×
26e46a9 compiler: LLVM backend — textual .ll emission at parity with cranelift
e52b010 bench: fib42.zig — Zig binary for the fib(42) cross-language comparison
```

## Where the project stands

- **m15 self-host fixpoint already landed** before this session
  (commits `1f21e9d` + `ffbc349`). `emerc.em` compiled by native
  emerc compiles itself byte-identically. That's the bytecoded
  fixpoint claim.
- **LLVM backend is now an opt-in path on `ember-build`**. Default
  is still cranelift. Both backends share the same frontend (lex /
  parse / check / lift / accum / inline / dead-let) and the same
  `libember_runtime.a`.
- **Performance**: Ember-LLVM is 0.97× Rust on fib42, 1.01× on
  the 500M-iter sum_loop. The 7% cranelift gap on serial loops is
  closed. See `compiler/benchmarks/README.md`.

## The user's bigger goal

"I want to compile Ember with Ember. So... I feel like we need the
LLVM."

That's two independent axes:

|                       | Bytecode only | Cranelift native | LLVM native |
| --------------------- | ------------- | ---------------- | ----------- |
| Rust-hosted compiler  | ember-vm      | ember-build (default) | **ember-build --backend=llvm (new)** |
| Ember-hosted compiler | **emerc.em (today)** | not done | not done |

This session moved us from the top-middle cell to also covering the
top-right cell. The bottom-right cell — `emerc.em` emitting native
binaries via LLVM — is the long-term goal and was not started.

## What `--backend=llvm` covers

30 test programs verified end-to-end (matching exit codes + stdout
under both backends):

- Core: IntLit / BoolLit / UnitLit / StringLit / Var / all BinOps /
  If (phi) / Let / Seq / Call / recursion
- var / inout / Borrow / Deref / Assign (handles post-lift
  box-address semantics)
- Strings: module-level `<{i64,i64,[N x i8]}>` constant with
  i64::MAX sentinel; `+ == !=` dispatch to ember_str_concat /
  ember_str_eq
- Records: `ember_record_new` + GEP stores/loads, per-field
  resource bitmap with retain calls
- Sums + match: `ember_sum_new` + tag-dispatch + phi merge;
  Variant / Bind / Wild patterns
- Closures: MakeClosure / EnvLoad / Apply; Call on local fn-typed
  binding routes to Apply
- Arrays / dicts / for: `ember_array_new` + `ember_array_push`
  for literals; for-loop with index alloca; `ember_dict_new` for
  DictEmpty
- Concurrency: Spawn (fn-pointer or closure-fat-pointer path);
  channel / send / recv / nursery_* externs
- MVS: `let y = x` / `y = x` on a record-typed binding emits
  `ember_record_clone` (deep cascade through resource fields)

## What `--backend=llvm` does NOT cover

Each errors cleanly with `llvm: unsupported expr: ...` and the
program falls back to cranelift if you drop the flag:

- Tuple
- Not (`!expr`)
- Throw
- DictEntry / SlotInsert (the Entry-pattern machinery from the
  Tier-0 typing rules)
- No DWARF — `lldb` source-line breakpoints don't work on
  `--backend=llvm` binaries

Each is a short extension against the same text-emission pattern.
The cranelift backend handles all of the above.

## Architectural decisions worth knowing

- **Textual `.ll` emission, not inkwell/llvm-sys.** ember-build
  writes a `.ll` file next to the requested output and shells out
  to `clang -O3` to compile and link. Apple clang handles `.ll`
  files directly; no separate `brew install llvm` needed. Picked
  this over inkwell because: (a) zero new Cargo deps, (b) trivial
  to mirror later when porting the emitter into `emerc.em`.

- **Uniform i64 ABI.** Every Ember value is i64 at the LLVM layer,
  matching cranelift. Bool comparisons go i1 → zext to i64.
  Pointers (record/array/dict/closure handles) are stored as i64
  and only re-cast via inttoptr/ptrtoint at access sites. LLVM's
  instcombine elides the round-trips.

- **Three-way binding kinds in FnCtx**: Value (immediate i64),
  VarSlot (alloca pointer-as-i64 for `var` locals), InoutSlot
  (i64 holding a pointer, for inout params and post-lift box
  captures). The lift pass rewrites mutable captures as
  `let n = __var_box_new(v)` — detected and bound as InoutSlot.

- **Assign / Borrow widened to accept Value bindings.** A Value
  binding's i64 may itself be a heap-box address after the lift
  pass; Assign/Borrow store/load through it. Cranelift makes the
  same trade. Post-lift trust is the ground truth.

- **inline_fn quirk**: it substitutes `Var(p)` but not `Call.f =
  p` references, so after inlining `apply(incr)`, the body's
  `f()` survives as `Call { f: "f", ... }` with `f` not in the
  global fn table. My `lower_call` checks `ctx.lookup(f)` first
  and reroutes to `lower_apply` if it's a local binding. Cranelift
  does the same dispatch.

## How to reproduce the benchmark numbers

```bash
# Build the four reference binaries.
rustc -O compiler/benchmarks/fib42.rs -o /tmp/fib42_rs
go    build                  -o /tmp/fib42_go  compiler/benchmarks/fib42.go
zig   build-exe -O ReleaseFast compiler/benchmarks/fib42.zig -femit-bin=/tmp/fib42_zig

# Build Ember under both backends.
cargo run --release -p ember_compiler --bin ember-build -- \
    compiler/benchmarks/fib42.em -o /tmp/fib42_em_cl   --backend=cranelift
cargo run --release -p ember_compiler --bin ember-build -- \
    compiler/benchmarks/fib42.em -o /tmp/fib42_em_llvm --backend=llvm

# Sanity: all five should print 267914296.
/tmp/fib42_rs; /tmp/fib42_zig; /tmp/fib42_go; /tmp/fib42_em_cl; /tmp/fib42_em_llvm

# Measure: trims warmup + two worst outliers from 15 runs.
python3 -c "
import subprocess, time, statistics
for name, cmd in [('rust',['/tmp/fib42_rs']),('zig',['/tmp/fib42_zig']),
                  ('go',['/tmp/fib42_go']),('ember-cl',['/tmp/fib42_em_cl']),
                  ('ember-llvm',['/tmp/fib42_em_llvm'])]:
    runs=[]
    for _ in range(15):
        t0=time.perf_counter()
        subprocess.run(cmd, stdout=subprocess.DEVNULL)
        runs.append((time.perf_counter()-t0)*1000)
    runs=sorted(runs[1:])[:-2]
    print(f'{name:<12} best={min(runs):4.0f}ms  median={statistics.median(runs):4.0f}ms')
"
```

## Three honest options for next session

1. **Rebuild the derived-workload benchmarks as checked-in
   `.em` programs**, then sweep under both backends. The current
   README's derived-workload table (10M field-read, 5M
   match-fresh-variant, 100M helper-call, 10k spawn+join, 500k
   string-heavy, 1M iter heap) is cranelift-only and the source
   programs were ad-hoc. Reconstructing them would quantify where
   LLVM helps record-, sum-, and helper-heavy code. Probably a day
   of work, ends with a fuller perf story.

2. **A3 — port the LLVM IR emitter into `emerc.em`**. The actual
   "Ember compiles Ember to native at LLVM quality" goal. Since
   `--backend=llvm` emits textual IR, A3 is structurally a port,
   not a redesign — `emerc.em` would emit the same `.ll` text
   that ember-build emits, then shell out to clang the same way.
   6-10 weeks realistic. The native-fixpoint claim falls out
   naturally once the port is done: native emerc → emerc.em →
   .ll → clang → native binary that compiles emerc.em →
   byte-identical .ll.

3. **Tighten the LLVM backend's coverage**: Tuple / Not / Throw /
   DictEntry / SlotInsert. Each is a short extension; cumulatively
   they unblock 5-10 more test programs and remove the
   "falls back to cranelift" footnote.

My recommendation if returning fresh: **option 1 then option 2**.
Option 1 is shippable in a session; option 2 is the strategic move
the user articulated. Option 3 is fill-in work better done as
needed.

## Key files for someone resuming

- `compiler/src/llvm.rs` (~1,900 lines) — the new backend, single
  file, no module deps beyond `ember_checker::ast`
- `compiler/src/main.rs` lines 35-110 — `Backend` enum,
  `--backend=llvm|cranelift` flag, dispatch
- `compiler/benchmarks/README.md` — perf story with both backends
  in the headline tables
- `compiler/tests/programs/` — 30+ programs that pass under both
  backends; useful smoke test for any change
- `runtime/src/lib.rs` — C-ABI surface; was untouched this
  session, both backends link the same staticlib

## Tasks at session end

All six tasks created during the session were completed:
1. LLVM backend: closures — done
2. LLVM backend: MVS record deep-copy — done
3. LLVM backend: arrays + dicts — done
4. LLVM backend: concurrency externs — done
5. Benchmark sweep under LLVM backend — done
6. Update compiler/benchmarks/README.md with LLVM column — done

No open work items in the task tracker. Pick from the three options
above next time.
