// inc_through_inout.em — the canonical inout-mutation demo.
//
// Before the checker accepted assign-through-inout + the `*x`
// deref operator, this program couldn't even type-check. Now
// inc actually increments via an inout pointer and the compiler
// lowers it correctly: *x is a load, x = ... is a store through
// the address passed by &n.
//
// Three increments should take n from 0 to 3.
// Exit code should be 3.

fn inc(x: inout Int) {
    x = *x + 1
}

fn main() -> Int {
    var n = 0
    inc(&n)
    inc(&n)
    inc(&n)
    n
}
