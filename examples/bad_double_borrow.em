// Should fail type-check: two inout borrows of `n` held simultaneously.

fn inc(x: inout Int) {
}

fn main() {
    var n = 0
    let a = &n
    let b = &n
    inc(&a)
}
