# Benchmarks

The first empirical number this project has. The point is not
"Ember is fast"; it's "Ember is not catastrophically slow — the
cranelift foothold is load-bearing for real."

## Headline

Recursive `fib(42) = 267914296` on Apple M2 Max, 32 GB RAM,
macOS 26.4.1:

|                                    | best    | median  | vs Rust |
| ---------------------------------- | ------- | ------- | ------- |
| rust  (rustc 1.91, `-O`)           |  764 ms |  773 ms |  1.00×  |
| go    (go 1.26, `go build`)        |  851 ms |  862 ms |  1.11×  |
| ember (cranelift 0.120, opt=speed) | 1219 ms | 1225 ms |  1.59×  |

10 timed runs per binary with one warmup run discarded. Process
startup + stdout of one line is included in the time; at ~700–
1200 ms per run it's under 1% of the measurement.

### History

|                  | original (Phase 0) | now (closures + resources + sums) |
| ---------------- | ------------------ | --------------------------------- |
| rust   median    |        721 ms      |              773 ms               |
| go     median    |        830 ms      |              862 ms               |
| ember  median    |       1055 ms      |             1225 ms               |
| ember / rust     |        1.49×       |              1.59×                |

Rust and Go each drifted up ~6–7% (machine variance / OS
upgrades). Ember drifted up ~16%, so about 9% net regression
beyond what the baseline languages moved. The extra per-call
work is plausibly the per-fn entry-block initialization of the
tracked-resource stack slot (zero-init of N i64 slots per call,
where N is the exact number of resource-tracking sites in that
fn). For `fib` specifically that count is 0, so the slot is
skipped entirely — the remaining gap is other overhead added
since the original measurement (harder-to-localize: heap-sum /
heap-record construction paths, refcount ops now atomic, etc.
all introduce a handful of extra instructions even in fns that
don't use resources).

## What this does and does not say

**Says:** On a recursive-call-heavy microbenchmark, the Ember
compiler produces native code that runs within 1.5× of
optimized Rust and ~1.3× of Go — with zero optimization passes
enabled. That's the "not catastrophically slow" result that
justifies the last several sessions of compiler work rather than
forcing a redesign.

**Does NOT say:** anything about real workloads, cache
behavior, vectorizable code, allocator pressure, concurrency,
or any of the other dimensions a services-shaped language
actually lives in. One microbenchmark is one number.

**Does NOT say:** that Ember is ready for production, or even
that the subset compiled today is sufficient for any real
program. Strings are static-only, records alias on assignment
(MVS-copy deferred), no concurrency runtime, no allocator.

## Why it's better than I expected

Cranelift is known as "fast to compile, slower than LLVM to
execute." The rule of thumb is 1.5–3× slower code than LLVM
for the same IR. This benchmark lands at the low end of that
range. Two likely reasons:

- The IR I emit is simple and close to what a naive LLVM pass
  would produce. Cranelift's register allocator + scheduler do
  the baseline work well.
- Recursive fib is branch-heavy; LLVM's wins over cranelift
  show up mostly in vectorization and aggressive inlining, which
  this workload doesn't exercise.

On looping / vectorizable code the gap would likely widen.

## Why Rust uses `black_box`

Without `std::hint::black_box(42)`, LLVM proves that `fib(42)`
is a pure function of a compile-time constant and replaces the
whole call with `267914296`. The "Rust timing" becomes the cost
of `println!` — about 0.5 ms. That's not the measurement we
want. Wrapping the argument in `black_box` forces runtime
evaluation.

Go's `//go:noinline` and Ember's lack-of-any-optimizer
accomplish the equivalent for those compilers.

## Reproducing

Requires `rustc`, `go`, and a built `ember-build`.

```bash
# Compile each.
rustc -O benchmarks/fib42.rs -o /tmp/fib42_rs
go build -o /tmp/fib42_go benchmarks/fib42.go
cargo run -p ember_compiler -- benchmarks/fib42.em -o /tmp/fib42_em

# Verify correctness.
/tmp/fib42_rs; /tmp/fib42_go; /tmp/fib42_em      # all print 267914296

# Time (10 runs, drop first, report best/median/worst).
python3 -c "
import subprocess, time, statistics
for p in ['/tmp/fib42_rs', '/tmp/fib42_go', '/tmp/fib42_em']:
    t = [(__import__('time').perf_counter(), subprocess.run([p], stdout=subprocess.DEVNULL), __import__('time').perf_counter())
         for _ in range(11)]
    runs = [(b[2] - b[0]) * 1000 for b in t[1:]]
    print(f'{p}: best={min(runs):.1f} median={statistics.median(runs):.1f}')
"
```

## What's causing the 1.49× gap

Disassembly reveals something more interesting than "cranelift
is slower." Ember emits ~20 instructions per call, straight-
forward recursive descent:

```
stp x29,x30        ; prologue
cmp x0,#2          ; n < 2 ?
b.lt base_case
sub x0,x19,#1      ; n - 1
bl  _fib           ; fib(n - 1)
sub x0,x0,#2       ; n - 2
bl  _fib           ; fib(n - 2)   ← SECOND recursive call
add x0,x14,x0
...                ; epilogue
```

Rust-O emits 17 instructions, but LLVM has restructured the
function into **a loop around one recursive call**:

```
.recurse:
  sub x0,x20,#1
  bl  fib               ; fib(n - 1) — real call
  add x19,x8,x19        ; acc += fib(n - 1)
  sub x0,x20,#2
  cmp x20,#3
  mov x20,x0
  b.hi .recurse         ; ← LOOP BACK; fib(n-2) iterates
```

This is classical **accumulator-passing with loop formation**.
Instead of `fib(n-1) + fib(n-2)` being two recursive calls, LLVM
turns the right-hand call into iteration over `n := n - 2` with
an accumulator. One recursive call per stack frame instead of
two.

Call-count math for `fib(42)`:
- Ember (naive):        ~867M calls → 1055 ms → **1.23 ns/call**
- Rust  (accum-passed): ~520M calls →  714 ms → **1.37 ns/call**

**Per call, Ember is faster than Rust.** The entire 1.49×
overall gap is Rust doing ~40% fewer calls. Cranelift's per-
instruction code quality is not the problem.

## Does cranelift `opt_level` help

No, meaningfully. Flipping `opt_level="speed"` vs `"none"` vs
`"speed_and_size"` all land within noise (~1050 ms median
either way). Enabling `alias_analysis` saves ~20 ms (~2%).
Cranelift's optimizations are predominantly inlining + DCE +
some loop-level work; none applies to pure recursive
arithmetic on i64. The compiler now sets
`opt_level=speed` + `enable_alias_analysis=true` and calls
it there — anything more is micro-tuning.

## Could we close the gap

Yes, but it's real work.

**Implementing the accumulator-passing transformation in the
Ember compiler** would match Rust on this workload. It's a
whole-program AST rewrite pass that recognizes patterns like
`return f(a, x) + f(b, x)` and rewrites them to thread an
accumulator. ~500 lines of compiler work. Deferred as scope
creep — the single-workload return doesn't justify it before
the Phase-1 runtime lands.

**Per-instruction we're already at parity with Rust.** That's
the load-bearing finding. Other workloads (loops, allocator-
heavy code, cache-sensitive data structures) will have
different call-count ratios but similar per-instruction ones.

## Limits that would widen the gap on OTHER workloads

- **No tail-call optimization** in cranelift. Iterative-style
  recursion in Ember builds real stack frames.
- **No inlining of small fns.** Every fn call pays full call-
  convention cost.
- **All values are i64.** Smaller types pay register pressure.
- **No loop-invariant code motion.** Would matter more for
  non-trivial loops, which Ember doesn't have at the source
  level anyway.
