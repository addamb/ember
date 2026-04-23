// higher_order.em — first compiled-closure smoke test.
//
// Takes a non-capturing lambda `{ x: Int in x + 1 }` and a starting
// Int 10, applies the lambda twice. Exit code 12.
//
// Exercises the full pipeline: parser accepts the lambda literal,
// checker synthesizes Ty::Fn(Int)->Int, lift pass rewrites to a
// top-level __closure_0 + Expr::FnRef, cranelift emits func_addr +
// call_indirect.

fn apply_twice(f: Fn(Int) -> Int, x: Int) -> Int {
    f(f(x))
}

fn main() -> Int {
    apply_twice({ x: Int in x + 1 }, 10)
}
