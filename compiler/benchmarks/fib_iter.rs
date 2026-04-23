// fib_iter.rs — iterative fib via tail recursion.
// Matches the Ember version's algorithm.

use std::hint::black_box;

#[inline(never)]
fn fib_iter(mut n: i64, mut a: i64, mut b: i64) -> i64 {
    loop {
        if n == 0 { return a; }
        let tmp = a + b;
        a = b;
        b = tmp;
        n -= 1;
    }
}

fn main() {
    println!("{}", fib_iter(black_box(42), 0, 1));
}
