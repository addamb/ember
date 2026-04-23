// 80_closures.em — closures in Ember.
//
// A lambda `{ x: Int in ... }` is a first-class fn value that
// captures from its lexical environment. Stored in bindings,
// passed, called via `f(arg)` or fully-parenthesized `(f)(arg)`.
//
// Not yet compiled to native code (see `ember-build` error
// message); runs in the tree-walker.
//
// Expected stdout:
//   6                (add1(5))
//   50               (mul(5, 10))
//   15               (make_adder(10)(5) — closure capture in action)

fn main() {
    let add1 = { x: Int in x + 1 }
    println_int(add1(5))

    let mul = { a: Int, b: Int in a * b }
    println_int(mul(5, 10))

    // Closure capture: make_adder returns a closure that captures n.
    let make_adder = { n: Int in
        { x: Int in x + n }
    }
    let add10 = make_adder(10)
    println_int(add10(5))
}
