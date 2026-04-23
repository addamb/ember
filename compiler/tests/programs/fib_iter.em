// fib_iter.em — iterative fib(42) via tail-recursion.
// With TCO, fib_iter runs as a loop — O(n) instead of exponential.
// fib(42) = 267914296.

fn fib_iter(n: Int, a: Int, b: Int) -> Int {
    if n == 0 {
        a
    } else {
        fib_iter(n - 1, b, a + b)
    }
}

fn main() {
    println_int(fib_iter(42, 0, 1))
}
