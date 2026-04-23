# Benchmarks

The first empirical number this project has. The point is not
"Ember is fast"; it's "Ember is not catastrophically slow — the
cranelift foothold is load-bearing for real."

## Headline

Recursive `fib(42) = 267914296` on Apple M2 Max, 32 GB RAM,
macOS 26.4.1:

|                                    | best    | median  | vs Rust |
| ---------------------------------- | ------- | ------- | ------- |
| rust  (rustc 1.91, `-O`)           |  715 ms |  721 ms |  1.00×  |
| go    (go 1.26, `go build`)        |  827 ms |  830 ms |  1.18×  |
| ember (cranelift 0.120, opt=speed) | 1045 ms | 1055 ms |  1.49×  |

10 timed runs per binary with one warmup run discarded. Process
startup + stdout of one line is included in the time; at ~700–
1000 ms per run it's under 1% of the measurement.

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

## opt_level=speed doesn't help here

The compiler sets `flag_builder.set("opt_level", "speed")`.
With or without that flag, the `fib(42)` timing is identical
to within the noise floor (1054 ms vs. 1056 ms median).
Cranelift's optimizations are predominantly inlining + dead-
code elimination + some loop-level work; none applies to
pure recursive arithmetic on 64-bit integers. The gap to Rust
is register allocation + calling-convention overhead + LLVM's
aggressive inlining of the base case, which cranelift doesn't
try to replicate.

Loop-heavy / SIMD-amenable workloads would likely widen the
Ember↔Rust gap; inlining-heavy code paths would narrow it.
One microbenchmark is one data point.

## Limits that would widen the gap

- **No tail-call optimization** in cranelift. Deep iterative-
  style recursion would build real stack frames in Ember where
  Rust's LLVM might fold them.
- **No inlining.** Every fn call pays the full call convention
  cost. `fib(n - 1) + fib(n - 2)` in Rust-O may inline the
  base case `n < 2` check so the branch becomes free; Ember
  has a real call every recursion level.
- **All values are i64.** Ember doesn't yet lower smaller
  types. For Int-only workloads this is fine; code that would
  use i32/i8 pays extra register pressure.
