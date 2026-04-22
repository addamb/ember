// 32_string_ops.em — str_len, str_at, str_sub, starts_with.
// Expected stdout:
//   5
//   e
//   ell
//   true

fn main() {
    let s = "hello"
    println(int_to_str(str_len(s)))
    println(str_at(s, 1))
    println(str_sub(s, 1, 4))
    if starts_with(s, "he") {
        println("true")
    } else {
        println("false")
    }
}
