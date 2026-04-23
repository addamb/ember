// array_typed.em — Phase 22: Array<T> in the type system.
// `for w in words` infers `String` from `words: Array<String>`
// without needing a `: String` annotation on the loop var.
// Also exercises Array<Sum> with inferred element type.
// stdout: alpha / beta / 7 / 9. Exit 0.

type Box { case I(Int) }

fn main() -> Int {
    var words: Array<String> = array_new(3)
    array_push(&words, "alpha")
    array_push(&words, "beta")
    for w in words {
        println_str(w)
    }
    var boxes: Array<Box> = array_new(6)
    array_push(&boxes, Box::I(7))
    array_push(&boxes, Box::I(9))
    for b in boxes {
        let n = match b { .I(v) => v }
        println_int(n)
    }
    0
}
