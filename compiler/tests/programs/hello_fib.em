// hello_fib.em — the first compiled Ember program with visible I/O.
//
// Prints fib(0)..fib(10) to stdout, each on its own line. Exits 0.
// This is a meaningful milestone: compiled Ember code now produces
// output rather than just an exit code, via a libember_runtime.a
// call to ember_println_int.

fn fib(n: Int) -> Int {
    if n < 2 {
        n
    } else {
        fib(n - 1) + fib(n - 2)
    }
}

fn report(i: Int) {
    println_int(fib(i))
}

fn main() -> Int {
    report(0)
    report(1)
    report(2)
    report(3)
    report(4)
    report(5)
    report(6)
    report(7)
    report(8)
    report(9)
    report(10)
    0
}
