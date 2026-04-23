// fib42.rs — benchmark: recursive fib(42) in Rust.
// Expected output: 267914296

use std::hint::black_box;

#[inline(never)]
fn fib(n: i64) -> i64 {
    if n < 2 { n } else { fib(n - 1) + fib(n - 2) }
}

fn main() {
    // black_box prevents LLVM from constant-folding fib(42) at
    // compile time — makes the measurement about runtime recursion,
    // not the optimizer's ability to prove purity.
    println!("{}", fib(black_box(42)));
}
