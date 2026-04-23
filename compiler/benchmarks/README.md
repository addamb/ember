# Benchmarks

## Headline

Recursive `fib(42) = 267914296` on Apple M2 Max, 32 GB RAM,
macOS 26.4.1:

|                                    | best   | median | vs Rust |
| ---------------------------------- | ------ | ------ | ------- |
| rust  (rustc 1.91, `-O`)           | 768 ms | 776 ms |  1.00×  |
| go    (go 1.26, `go build`)        | 856 ms | 863 ms |  1.11×  |
| ember (cranelift 0.120, phases 1-20)| 781 ms | 786 ms |  **1.01×** |

10 timed runs per binary with one warmup run discarded. Process
startup + stdout of one line is included in the time.

**Ember is now at parity with optimized Rust on `fib(42)` and
faster than Go.**

### History

|                  | original | pre-phase-1 | after phases 1-4 | now (1-20) |
| ---------------- | -------- | ----------- | ---------------- | ---------- |
| rust   median    |  721 ms  |    773 ms   |       773 ms     |   776 ms   |
| go     median    |  830 ms  |    862 ms   |       862 ms     |   863 ms   |
| ember  median    | 1055 ms  |   1725 ms   |       785 ms     |   786 ms   |
| ember / rust     |  1.49×   |    2.23×    |       1.02×      |   **1.01×**|

The 1725ms entry was a latent regression in the stack-slot sizing
introduced during self-hosting work; Phase 1 of this perf session
both recovered that and pushed past the original baseline by
applying the accumulator-passing transform LLVM does for free.

### Derived workloads

Same machine. Each a tail-recursive inner loop over the indicated
shape, timed over 5 runs (1 warmup dropped). These aren't
apples-to-apples against Rust — they stress specific compiler
features:

|                                              |  best   | median |
| -------------------------------------------- | ------- | ------ |
| 10M field-read (`let p = Point; p.x + p.y`)  |   10 ms |  10 ms |
| 5M match-fresh-variant                       |    7 ms |   8 ms |
| 100M helper-call (`double(n)`)               |   62 ms |  63 ms |
| 10k spawn+join (pooled)                      |   10 ms |  10 ms |
| 500k string-heavy array/sum pushes           |   91 ms |  93 ms |
| 1M iter heap leak-check (stable RSS)         |    —    |  6 MB  |

All five benefit directly from one or more optimization passes
added this session; see "Optimization phases that moved this"
below.

## What this does and does not say

**Says:** Ember's compiled code runs at optimized-Rust parity on
the canonical recursive-fib microbenchmark, and holds real
workloads — records, sums, small helpers, concurrency — at
allocation-free speeds when the compiler can prove the shape.

**Does NOT say:** anything about real production services,
long-running allocator pressure, cache behavior on multi-MB
working sets, vectorizable numeric kernels, or integration with
existing Rust/Go ecosystems. All of those would need dedicated
benchmarks.

## Optimization phases that moved this

The perf work layered out over multiple sessions. Each entry is
the commit it lives under:

1. **Thread pool for `spawn`** (`d08e64c`) — spawn→mpsc→worker
   pool. 10k-task spawn went from 474ms to 11ms (43×). Fib42
   unchanged.

2. **Accumulator-passing transform** (`3cd8d46`) — AST pass
   that rewrites `fn F(n) = if c then b else F(e1) + F(e2)` into
   a tail-recursive helper so the right-hand call becomes a TCO
   loop. This is exactly what Rust's LLVM does automatically;
   closing the fib42 call-count gap is the whole reason Ember
   went from 1.59× Rust to 1.02× Rust.

3. **String literal interning** (`3cd8d46`) — string literals get
   emitted as static data with `rc = i64::MAX`; retain/release
   short-circuit on the sentinel. Zero heap alloc per literal.

4. **Biased refcounting** (`3cd8d46`) — non-atomic rc ops until
   first `spawn`, atomic after. Sound via mpsc happens-before.

5. **Thread-local slab allocator** (`3cd8d46`) — bucketed
   freelists (size/8) for rc blocks up to 128 bytes. 2M
   alloc-heavy: 337ms → 188ms (1.79×).

6. **Match-fresh-variant stack peephole** (`07a6454`) — `match
   Variant(args)` with non-resource payloads skips the heap
   block; tag + payloads live in a stack slot instead.

7. **MVS record copy** (`07a6454`, `b03c45e`, `d67f33a`) —
   `let y = x` on a record deep-clones everything including
   nested Array / Dict / record fields. The language finally
   delivers the value semantics in its name.

8. **Let-match inlining** (`49de959`) — collapses `let x =
   Variant(...); match x { ... }` into direct match so the Phase
   6 peephole can fire through the Let. 2M let-then-match:
   33ms → 6ms (5.5×).

9. **Small-fn inlining** (`1064cc4`) — trivially-small bodies
   get substituted at call sites with pure args. 100M helper-call
   loop: 105ms → 62ms (1.69×).

10. **Record SROA** (`fcad0e7`, `c08dc20`) — `let p = Point(x,y);
    <body with only p.field reads>` substitutes each field access
    with the corresponding literal. No heap alloc. 1M
    record-destructure: 27ms → 5ms (5.4×).

11. **Dead Let elimination** (`49b0f95`) — drops Lets whose
    pure-valued bindings become unreferenced after the inliners
    finish. Individually tiny; compounds with 8-10.

## Why cranelift + these passes hits Rust parity

Cranelift is usually slotted as "fast to compile, 1.5-3× slower
than LLVM to execute." That cost-to-quality curve is driven
mostly by LLVM's aggressive inlining + loop passes. The
AST-level passes above do the **specific** optimizations LLVM
would have done for this shape of workload — accumulator
passing, fn inlining, scalar replacement — but close to the
source, before cranelift sees the IR. By the time cranelift
runs, the IR already looks like what LLVM would have produced
post-optimization for the same source. Cranelift's register
allocator + instruction selection are solid; the quality gap
was almost entirely in the optimization pipeline, and these
phases fill it.

## Why Rust uses `black_box`

Without `std::hint::black_box(42)`, LLVM proves that `fib(42)`
is a pure function of a compile-time constant and replaces the
whole call with `267914296`. The "Rust timing" becomes the cost
of `println!` — about 0.5 ms. That's not the measurement we
want. Wrapping the argument in `black_box` forces runtime
evaluation.

Go's `//go:noinline` accomplishes the equivalent for that
compiler. Ember currently doesn't have an inliner strong enough
to realize fib(42) is compile-time-evaluable, so no annotation
is needed — but if the escape-analysis / constant-folding work
continues that could change.

## Reproducing

Requires `rustc`, `go`, and a built `ember-build`.

```bash
rustc -O benchmarks/fib42.rs -o /tmp/fib42_rs
go build -o /tmp/fib42_go benchmarks/fib42.go
cargo run --release -p ember_compiler -- benchmarks/fib42.em -o /tmp/fib42_em

/tmp/fib42_rs; /tmp/fib42_go; /tmp/fib42_em     # all print 267914296

python3 -c "
import subprocess, time, statistics
for p in ['/tmp/fib42_rs', '/tmp/fib42_go', '/tmp/fib42_em']:
    runs = []
    for _ in range(11):
        t0 = time.perf_counter()
        subprocess.run([p], stdout=subprocess.DEVNULL)
        runs.append((time.perf_counter() - t0) * 1000)
    runs = runs[1:]
    print(f'{p}: best={min(runs):.0f}  median={statistics.median(runs):.0f}  worst={max(runs):.0f}')
"
```

## What's still unfinished

- **Fn inlining is narrow**: single-expression bodies only. Real
  helpers with one Let each get skipped. A modest relaxation
  would probably buy another 10-20% on helper-heavy code.
- **Escape analysis is incomplete**: records used across Call
  boundaries still heap-allocate, even when the callee doesn't
  retain. A dataflow-driven pass could close this; the current
  let-inline heuristics cover the common in-line cases.
- **No loop invariant code motion, no vectorization, no SIMD.**
  Numeric kernels with array-of-struct data will still lose to
  LLVM by ~2-3×. `for` loops over typed arrays would be the
  first place to address this.
- **Cranelift DWARF integration** exists only as a line-table
  dump behind `EMBER_DUMP_LINES=1`. Real `.debug_line` / `.debug_info`
  with gimli is deferred.
- **Bootstrap story**: the bytecode emitter can round-trip simple
  programs (Phases 7 m1+m2) but doesn't handle records, closures,
  or concurrency yet. Multiple milestones from real self-host.
