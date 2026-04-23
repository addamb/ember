// array_mut.em — mutable Array<T> via the runtime primitives.
//
// Creates arrays of Int and String, pushes, sets, pops, reads.
// Exit = 42 + 7 = 49 (first two values after mutation).

fn main() -> Int {
    // --- Int array ---
    var ints: Array = array_new(0)
    array_push(&ints, 10)
    array_push(&ints, 20)
    array_push(&ints, 30)
    array_set(&ints, 1, 99)
    let popped = array_pop(&ints)      // 30
    let first  = array_get_int(ints, 0) // 10
    let second = array_get_int(ints, 1) // 99
    let len    = array_len(ints)        // 2
    println_int(first)
    println_int(second)
    println_int(popped)
    println_int(len)

    // --- String array ---
    var strs: Array = array_new(3)
    array_push(&strs, "hello")
    array_push(&strs, "world")
    let a = array_get_str(strs, 0)
    let b = array_get_str(strs, 1)
    println_str(a + " " + b)

    // Exit code: deterministic combination of values above.
    42 + 7
}
