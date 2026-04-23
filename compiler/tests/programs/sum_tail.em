// sum_tail.em — tail-recursive sum 1+2+...+n.
// Tests TCO: sum_tail(1000, 0) without TCO would blow the stack;
// with TCO this is a loop.
// 1+2+...+1000 = 500500. exit code = 500500 mod 256 = 180.

fn sum_tail(n: Int, acc: Int) -> Int {
    if n == 0 {
        acc
    } else {
        sum_tail(n - 1, acc + n)
    }
}

fn main() -> Int {
    sum_tail(1000, 0)
}
