// hello_str.em — smoke test for compiled strings.
//
// Exercises: string literals, concatenation via `+`, string
// equality via `==`, println_str. Expected output:
//   Hello, world!
//   matched
// with exit code 0.

fn greet(who: String) -> String {
    "Hello, " + who + "!"
}

fn main() -> Int {
    let msg = greet("world")
    println_str(msg)
    let expected = "Hello, world!"
    if msg == expected {
        println_str("matched")
        0
    } else {
        println_str("mismatched")
        1
    }
}
