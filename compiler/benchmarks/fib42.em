// fib42.em — benchmark: recursive fib(42) in Ember.
// Expected output: 267914296

fn fib(n: Int) -> Int {
    if n < 2 {
        n
    } else {
        fib(n - 1) + fib(n - 2)
    }
}

fn main() {
    println_int(fib(42))
}
