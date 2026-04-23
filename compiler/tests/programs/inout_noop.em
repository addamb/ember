// inout_noop.em — inout parameter + Borrow + Call compile.
//
// `touch` has an empty body because the source language as checked
// doesn't permit assignment through inout params (a known language
// limitation noted in WRITEUP). The point of the test is that the
// full pipeline compiles:
//   - `var n` gets a stack slot.
//   - `&n` produces the address via stack_addr.
//   - `touch` receives an i64 pointer as its inout param.
//   - Post-call, `n` is still 42 (body was a no-op).
//
// Exit code should be 42.

fn touch(x: inout Int) {
}

fn main() -> Int {
    var n = 42
    touch(&n)
    touch(&n)
    n
}
