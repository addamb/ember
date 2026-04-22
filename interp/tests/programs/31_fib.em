// 31_fib.em — recursive fib + int_to_str + println.
// Expected stdout: 55

fn fib(n: Int) -> Int {
    if n == 0 {
        0
    } else if n == 1 {
        1
    } else {
        fib(n - 1) + fib(n - 2)
    }
}

fn main() {
    println(int_to_str(fib(10)))
}
