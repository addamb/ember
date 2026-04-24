# Benchmarks

## Headline

Recursive `fib(42) = 267914296` on Apple M2 Max, 32 GB RAM, macOS
26.4.1. Each binary is run 14 times (1 warmup dropped + 2 worst
outliers trimmed); process startup and one line of stdout are
included in the time.

|                                           |  best  | median | vs Rust |
| ----------------------------------------- | ------ | ------ | ------- |
| rust       (rustc 1.91, `-O`)             | 766 ms | 773 ms |  1.00×  |
| zig        (zig 0.15, `-O ReleaseFast`)   | 766 ms | 769 ms |  1.00×  |
| **ember-llvm** (cranelift 0.120 → LLVM 17)    | **750 ms** | **752 ms** | **0.97×**  |
| ember-cl   (cranelift 0.120, phases 1-20) | 776 ms | 781 ms |  1.01×  |
| go         (go 1.26, `go build`)          | 862 ms | 866 ms |  1.12×  |

**Ember under the LLVM backend is now marginally ahead of Rust and
Zig on `fib(42)`, and cranelift-backed Ember is at statistical
parity.** Go trails by its usual fixed margin.

### Serial loop

A 500M-iter hash recurrence `acc = acc * 31 + i` — non-vectorizable
(each iter data-depends on the previous), forces the compiler to
emit a real multiply-add-store chain. This is the workload shape
where cranelift's register allocator typically sits 5-10% behind
LLVM, and where the new LLVM backend closes that gap. Same trimming
protocol, N passed as a runtime argv arg to block closed-form
folding:

|                                    |  best  | median | vs Rust |
| ---------------------------------- | ------ | ------ | ------- |
| rust       (rustc 1.91, `-O`)      | 439 ms | 442 ms | 1.00×   |
| zig        (`-O ReleaseFast`)      | 438 ms | 444 ms | 1.00×   |
| go         (`go build`)            | 440 ms | 447 ms | 1.01×   |
| **ember-llvm** (`--backend=llvm`)      | **444 ms** | **447 ms** | **1.01×**   |
| ember-cl   (`--backend=cranelift`) | 468 ms | 473 ms | 1.07×   |

### History

|                    | original | pre-phase-1 | after phases 1-4 | phases 1-20 | + LLVM backend |
| ------------------ | -------- | ----------- | ---------------- | ----------- | -------------- |
| rust   median      |  721 ms  |    773 ms   |       773 ms     |   776 ms    |   773 ms       |
| go     median      |  830 ms  |    862 ms   |       862 ms     |   863 ms    |   866 ms       |
| ember  median      | 1055 ms  |   1725 ms   |       785 ms     |   786 ms    |   **752 ms**   |
| ember / rust       |  1.49×   |    2.23×    |       1.02×      |   1.01×     |   **0.97×**    |

The 1725ms entry was a latent stack-slot sizing regression from
self-hosting work. Phase 1 recovered it and pushed past baseline via
accumulator-passing. Phases 1-20 closed the gap to LLVM-parity for
fib-shaped code. The final column adds the opt-in LLVM backend
(landed 2026-04-24, commit 26e46a9), which eliminates the residual
gap on workloads where cranelift-specific weaknesses still mattered.

### Derived workloads (cranelift-only, phases 1-20)

Same machine, 5 runs each (1 warmup dropped). These aren't
apples-to-apples against Rust — they stress specific compiler
features and aren't yet re-measured under the LLVM backend:

|                                              |  best   | median |
| -------------------------------------------- | ------- | ------ |
| 10M field-read (`let p = Point; p.x + p.y`)  |   10 ms |  10 ms |
| 5M match-fresh-variant                       |    7 ms |   8 ms |
| 100M helper-call (`double(n)`)               |   62 ms |  63 ms |
| 10k spawn+join (pooled)                      |   10 ms |  10 ms |
| 500k string-heavy array/sum pushes           |   91 ms |  93 ms |
| 1M iter heap leak-check (stable RSS)         |    —    |  6 MB  |

All five benefit directly from one or more optimization passes
added during phases 1-20; see "Optimization phases that moved
this" below.

## What this does and does not say

**Says:** Ember's compiled code runs at optimized-Rust parity on
the canonical recursive-fib microbenchmark, and holds real
workloads — records, sums, small helpers, concurrency — at
allocation-free speeds when the compiler can prove the shape.
With the LLVM backend opt-in, the 5-10% cranelift gap on
register-allocator-bound and loop-transform-bound code closes
entirely.

**Does NOT say:** anything about real production services,
long-running allocator pressure, cache behavior on multi-MB
working sets, vectorizable numeric kernels, or integration with
existing Rust/Go ecosystems. All of those would need dedicated
benchmarks.

## The LLVM backend

Opt in per-invocation with `--backend=llvm`. The default remains
cranelift.

```bash
ember-build fib42.em -o /tmp/fib42_em --backend=llvm
```

Mechanics: ember-build emits a `.ll` file next to the requested
output, then shells out to `clang -O3` to compile and link against
the existing `libember_runtime.a`. No runtime changes were needed
— the LLVM-emitted code and the cranelift-emitted code share the
same C ABI into the runtime crate. No inkwell / llvm-sys
dependency; the `.ll` is produced directly as text and clang drives
the rest.

Coverage matches the working subset of the cranelift backend (30
test programs produce matching exit codes + stdout under both
backends): IntLit / BoolLit / UnitLit / StringLit / Var / all
BinOps / If / Let / Seq / Call / recursion, var / inout via
alloca + ptrtoint-as-i64, records (incl. resource-field retains),
sums + match, closures (MakeClosure / EnvLoad / Apply), arrays +
dicts + for loops, concurrency externs (spawn, join, channel,
nursery), and MVS record deep-copy via `ember_record_clone`.

Still unsupported on the LLVM backend (defers to cranelift):
Tuple, Not, Throw, DictEntry, SlotInsert. Each is a short
extension against the same text-emission pattern.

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

12. **LLVM backend** (`26e46a9`) — opt-in textual-IR emitter that
    hands off to `clang -O3`. Closes the residual 7% cranelift
    gap on serial-loop code (sum_loop: 473ms → 447ms) and pulls
    fib(42) ahead of Rust (781ms → 752ms). The eleven AST-level
    phases above still do most of the work; LLVM's pass pipeline
    then picks up register allocation, LICM, and TRE on top.

## Why cranelift + these passes hits Rust parity

Cranelift is usually slotted as "fast to compile, 1.5-3× slower
than LLVM to execute." That cost-to-quality curve is driven
mostly by LLVM's aggressive inlining + loop passes. The AST-level
passes above do the **specific** optimizations LLVM would have
done for this shape of workload — accumulator passing, fn
inlining, scalar replacement — but close to the source, before
cranelift sees the IR. By the time cranelift runs, the IR
already looks like what LLVM would have produced post-optimization
for the same source. Cranelift's register allocator + instruction
selection are solid; the quality gap was almost entirely in the
optimization pipeline, and these phases fill it.

On workload shapes where the gap isn't closable by AST-level
passes (tight serial loops dependent on LLVM's register allocator
tuning, numeric kernels that want LICM / vectorization), the LLVM
backend is the escape hatch. Same compiler frontend, same runtime,
different codegen pipeline.

## Why Rust uses `black_box`

Without `std::hint::black_box(42)`, LLVM proves that `fib(42)` is
a pure function of a compile-time constant and replaces the whole
call with `267914296`. The "Rust timing" becomes the cost of
`println!` — about 0.5 ms. That's not the measurement we want.
Wrapping the argument in `black_box` forces runtime evaluation.

Go's `//go:noinline` accomplishes the equivalent for that
compiler. Zig's `fib42.zig` uses a `*volatile i64` read on the
argument to block LLVM's constant-prop pipeline. Ember currently
doesn't have an inliner strong enough to realize `fib(42)` is
compile-time-evaluable under either backend, so no annotation is
needed — but if the escape-analysis / constant-folding work
continues that could change.

## Reproducing

Requires `rustc`, `go`, `zig`, and a built `ember-build`. Apple
clang (bundled with Xcode CLT) handles the `.ll` files directly;
no separate LLVM install needed.

```bash
# Build the four reference binaries.
rustc -O benchmarks/fib42.rs -o /tmp/fib42_rs
go    build                  -o /tmp/fib42_go  benchmarks/fib42.go
zig   build-exe -O ReleaseFast benchmarks/fib42.zig -femit-bin=/tmp/fib42_zig

# Build Ember under both backends.
cargo run --release -p ember_compiler --bin ember-build -- \
    benchmarks/fib42.em -o /tmp/fib42_em_cl   --backend=cranelift
cargo run --release -p ember_compiler --bin ember-build -- \
    benchmarks/fib42.em -o /tmp/fib42_em_llvm --backend=llvm

# Sanity — all five should print 267914296.
/tmp/fib42_rs; /tmp/fib42_zig; /tmp/fib42_go; /tmp/fib42_em_cl; /tmp/fib42_em_llvm

# Measure. Trims warmup + two worst outliers from 15 runs.
python3 -c "
import subprocess, time, statistics
bins = [('rust',       ['/tmp/fib42_rs']),
        ('zig',        ['/tmp/fib42_zig']),
        ('go',         ['/tmp/fib42_go']),
        ('ember-cl',   ['/tmp/fib42_em_cl']),
        ('ember-llvm', ['/tmp/fib42_em_llvm'])]
for name, cmd in bins:
    runs = []
    for _ in range(15):
        t0 = time.perf_counter()
        subprocess.run(cmd, stdout=subprocess.DEVNULL)
        runs.append((time.perf_counter() - t0) * 1000)
    runs = sorted(runs[1:])[:-2]
    print(f'{name:<12} best={min(runs):4.0f}ms  median={statistics.median(runs):4.0f}ms')
"
```

## What's still unfinished

- **Fn inlining is narrow**: single-expression bodies only. Real
  helpers with one Let each get skipped. A modest relaxation
  would probably buy another 10-20% on helper-heavy code under
  cranelift; under LLVM, the `-O3` inliner picks up most of
  these once ember-build emits them as direct C-ABI calls.
- **Escape analysis is incomplete**: records used across Call
  boundaries still heap-allocate, even when the callee doesn't
  retain. A dataflow-driven pass could close this; the current
  let-inline heuristics cover the common in-line cases.
- **No loop invariant code motion, no vectorization, no SIMD
  under cranelift.** LLVM's backend handles these on its own once
  the IR reaches it, so numeric kernels with vectorizable shapes
  can prefer `--backend=llvm`. A proper comparison against Rust
  on a Mandelbrot-shape kernel would be the next useful data
  point.
- **DWARF integration** exists only for the cranelift path, via
  gimli (see `compiler/src/dwarf.rs`). The LLVM backend emits no
  debug info yet — `clang -O3` strips any metadata we haven't
  produced, so lldb source-line breakpoints don't work on
  `--backend=llvm` binaries.
- **LLVM backend coverage gaps**: Tuple, Not, Throw, DictEntry,
  and SlotInsert still error out under `--backend=llvm`. Each
  is a short extension against the same text-emission pattern;
  cranelift stays the default for programs that need them.
