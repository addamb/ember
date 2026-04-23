// 23_inout_deref.em — deref (*x) + assign-through-inout.
//
// Before the `*x` deref operator + checker accepting assign to
// an inout target, Ember couldn't express "increment through
// inout" in user code. Now it can. This test verifies the
// interpreter honors both — three calls should bump n from
// 0 to 3.
//
// Expected stdout: 3

fn inc(x: inout Int) {
    x = *x + 1
}

fn main() {
    var n = 0
    inc(&n)
    inc(&n)
    inc(&n)
    println(int_to_str(n))
}
