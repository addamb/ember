// 20_call_inout_noop.em — inout parameter threading.
//
// Calls a fn with `&n`. The fn body is empty (the Ember source
// language as currently checked doesn't permit assignment through
// an inout param — that's a known limitation upstream of this
// interpreter), so n stays 42. The point of the test is to
// exercise &-borrow + Call + inout-param binding end-to-end,
// which is the Rule 3 runtime path.
//
// Expected stdout: 42

fn touch(x: inout Int) {
}

fn main() -> Int {
    var n = 42
    touch(&n)
    touch(&n)    // sequential borrows; second call must also accept
    n
}
