// array_lit.em — Phase 23: [a, b, c] array-literal syntax with
// element-type inference. Element type flows from the first item
// into Array<T>, which `for` then consumes for the loop binding.
// Sum = 1+2+3+4+5 = 15.

fn main() -> Int {
    let xs = [1, 2, 3, 4, 5]
    var total: Int = 0
    for x in xs {
        total = total + x
    }
    total
}
