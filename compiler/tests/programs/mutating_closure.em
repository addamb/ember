// mutating_closure.em — ref-capture of a mutable outer binding.
//
// `counter` is a `var` in main's frame. The closure captures it
// by reference (env stores counter's heap-boxed address). Inside
// the closure, the assignment writes through that address and
// the mutation is visible to subsequent `counter` reads in main.

fn apply(f: Fn() -> Int) -> Int {
    f()
}

fn main() -> Int {
    var counter = 0
    let incr = { () in
        counter = counter + 1
        counter
    }
    apply(incr)
    apply(incr)
    counter
}
