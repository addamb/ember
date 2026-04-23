// for_typed.em — Phase 21: typed for-loop bindings.
// Iterates a String array and a sum-valued array, prints each.
// Exit = 0 on success. stdout: alpha / beta / gamma / 1 / 2 / 3.

type Box { case I(Int) }

fn main() -> Int {
    var words: Array = array_new(3)
    array_push(&words, "alpha")
    array_push(&words, "beta")
    array_push(&words, "gamma")
    for w: String in words {
        println_str(w)
    }
    var boxes: Array = array_new(6)          // value_kind = Sum
    array_push(&boxes, Box::I(1))
    array_push(&boxes, Box::I(2))
    array_push(&boxes, Box::I(3))
    for b: Box in boxes {
        let n = match b { .I(v) => v }
        println_int(n)
    }
    0
}
