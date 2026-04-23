// fib.em — recursive Fibonacci compiled to native code.
// Exit code should be 55 (fib(10)).

fn fib(n: Int) -> Int {
    if n < 2 {
        n
    } else {
        fib(n - 1) + fib(n - 2)
    }
}

fn main() -> Int {
    fib(10)
}
