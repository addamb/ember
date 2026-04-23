// call_chain.em — non-recursive multi-fn composition.
// Exit code: 11 (double(5) + 1).

fn double(n: Int) -> Int {
    n * 2
}

fn inc(n: Int) -> Int {
    n + 1
}

fn main() -> Int {
    inc(double(5))
}
