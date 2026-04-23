// for_loop.em — Phase 14: `for x in arr` iterates an Int array
// with a real cranelift loop (no closure, no recursion).
// Builds [1, 2, 3, 4, 5, 6, 7, 8, 9, 10], sums via for-loop.
// Exit = 55.

fn main() -> Int {
    var arr: Array = array_new(0)
    array_push(&arr, 1)
    array_push(&arr, 2)
    array_push(&arr, 3)
    array_push(&arr, 4)
    array_push(&arr, 5)
    array_push(&arr, 6)
    array_push(&arr, 7)
    array_push(&arr, 8)
    array_push(&arr, 9)
    array_push(&arr, 10)
    var total: Int = 0
    for x in arr {
        total = total + x
    }
    total
}
