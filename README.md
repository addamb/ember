# Ember

A research prototype of a memory-safe systems language built around
**mutable value semantics + `inout` subscripts** — the goal is Rust-class
control without lifetime annotations.

You never write a lifetime. The checker never asks for one. When it
can't prove exclusivity, the error message says "restructure this code"
instead of "add a `'a`".

> Status: research prototype. The hardest technical risk — that MVS
> with `inout` composes for nested mutation — is retired. Ecosystem,
> tooling, and stdlib surface are not. See
> [`WRITEUP.md`](WRITEUP.md) for the full design + post-mortem.

---

## What's in the box

```
checker/    type checker     ~3,300 lines Rust    24/24 hand-built tests pass
interp/     tree-walker       ~1,500 lines Rust    hosts a lexer/parser/checker written in Ember
compiler/   native backend     ~800+ lines Rust    cranelift (default) + LLVM (opt-in)
runtime/    C-ABI staticlib                       linked into compiled Ember binaries
stage0/     design artifacts                      typing rules, paper programs, codegen strategy
examples/   sample programs                       url_shortener.em runs through the full pipeline
```

Workspace members all live in one Cargo workspace. Edition 2024.

## Quick start

```bash
# Type-check + run a program (tree-walker)
cargo run -p ember_interp --bin ember-run -- examples/simple.em

# Compile to a native binary (cranelift backend, default)
cargo run --release -p ember_compiler --bin ember-build -- \
    compiler/benchmarks/fib42.em -o /tmp/fib42
/tmp/fib42

# Same, but emit textual LLVM IR and let clang -O3 finish the job
cargo run --release -p ember_compiler --bin ember-build -- \
    compiler/benchmarks/fib42.em -o /tmp/fib42_llvm --backend=llvm

# Run the type-checker test suite
cargo test -p ember_checker
```

## A taste of the language

The recursive `inout` example that the whole pitch lives or dies on:

```ember
type Chain { case Next(Chain) case End }

fn descend(c: inout Chain) {
    match c {
        .Next(inner) => descend(&inner),
        .End         => (),
    }
}

fn main() {
    var n = 0
    inc(&n)
    inc(&n)
}
```

No lifetimes, no `&'a mut`, no manual reborrows. The checker proves
exclusivity through the recursion using region polymorphism on the
function signature.

## Backends and performance

`fib(42)` on Apple M2 Max, median of 14 trimmed runs:

|                                          |  median  | vs Rust |
| ---------------------------------------- | -------- | ------- |
| rust       (rustc 1.91, `-O`)            |  773 ms  |  1.00×  |
| zig        (zig 0.15, `-O ReleaseFast`)  |  769 ms  |  1.00×  |
| **ember-llvm** (`--backend=llvm`)        |  **752 ms**  |  **0.97×**  |
| ember-cl   (`--backend=cranelift`)       |  781 ms  |  1.01×  |
| go         (go 1.26)                     |  866 ms  |  1.12×  |

Both backends share the frontend (lex / parse / check / lift / accum /
inline / dead-let) and the same `libember_runtime.a`. The cranelift
path wins on compile time; the LLVM path closes the residual gap on
register-allocator-bound and loop-heavy code. Full perf story and
reproduction recipe in [`compiler/benchmarks/README.md`](compiler/benchmarks/README.md).

## Self-hosting

`emberc.em` (Ember's compiler, written in Ember) compiled by native
`emberc` compiles itself **byte-identically**. The bytecoded fixpoint
claim holds; the native-LLVM fixpoint is the long-term goal and isn't
done yet.

Three Ember programs running on the tree-walker round out the
self-hosting evidence:

- `interp/tests/programs/50_lexer.em` — 193-line lexer-in-Ember
- `interp/tests/programs/60_parser_v1.em` — 1,738-line parser-in-Ember
- `interp/tests/programs/70_checker_v1.em` — 651-line checker-in-Ember

## Honest caveats

This is a prototype. Specifically:

- **Parse-and-ignore surface features.** `async`/`await`/`try`,
  `pub`, `actor`, `impl Trait`, dict literals, string interpolation,
  generics — all parse but don't type-check or codegen. The
  parser grew to admit `examples/url_shortener.em`; it stops where
  that file does.
- **No concurrent runtime in the interpreter.** The codegen path
  has spawn / channels / nursery externs; the tree-walker is
  single-threaded.
- **Stdlib is signatures, not implementations.** The interpreter
  has 24 FFI builtins (I/O, strings, files); enough for the
  playground, not enough for services.
- **No generics, no trait methods that actually dispatch, no
  closures that close.**
- **LLVM backend coverage gaps**: Tuple, Not, Throw, DictEntry,
  SlotInsert still error under `--backend=llvm` and need cranelift.

The Stage-2 [WRITEUP](WRITEUP.md) section "Honest caveats" goes
through every one of these in detail.

## Reading order

1. [`stage0/type_rules.md`](stage0/type_rules.md) — formal typing rules (~550 lines)
2. [`WRITEUP.md`](WRITEUP.md) — design + post-mortem (~800 lines)
3. [`examples/simple.em`](examples/simple.em) — smallest accepted program
4. [`checker/src/check.rs`](checker/src/check.rs) — type checker
5. [`examples/url_shortener.em`](examples/url_shortener.em) — 194-line service that survives the pipeline
6. [`stage0/codegen_strategy.md`](stage0/codegen_strategy.md) — why cranelift, then LLVM
7. [`compiler/benchmarks/README.md`](compiler/benchmarks/README.md) — perf story
8. [`SESSION_NOTES.md`](SESSION_NOTES.md) — pickup notes from the last session

## License

If you want to continue this project: it's yours. If you want to fork
the ideas into something different: also fine. The design work done
here is more valuable shared than hoarded.
