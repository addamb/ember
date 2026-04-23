// capturing_closure.em — a lambda that captures a local binding.
//
// `n` is a let in main's frame; the lambda `{ x: Int in x + n }`
// reads `n` from its captured env (stored in a heap env block via
// ember_closure_alloc, addressed through the closure's fat
// pointer). apply_twice invokes the closure indirectly.
//
// 10 + 5 + 5 = 20.

fn apply_twice(f: Fn(Int) -> Int, x: Int) -> Int {
    f(f(x))
}

fn main() -> Int {
    let n = 5
    apply_twice({ x: Int in x + n }, 10)
}
