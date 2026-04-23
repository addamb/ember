// spawn_parallel.em — demonstrates real parallelism via spawn.
//
// Each task computes fib(35) — meaningful CPU work (~50 ms per
// task on modern hardware). Serial execution would take ~100 ms;
// parallel execution across two OS threads, ~50 ms. Timing the
// binary with `time` on a multi-core machine should show it's
// markedly faster than sum-of-individual-fib-timings.
//
// Expected output: 9227465 printed twice (both fib(35)), exit 0.

fn fib(n: Int) -> Int {
    if n < 2 {
        n
    } else {
        fib(n - 1) + fib(n - 2)
    }
}

fn task_work() {
    println_int(fib(35))
}

fn main() -> Int {
    let t1 = spawn task_work
    let t2 = spawn task_work
    join(t1)
    join(t2)
    0
}
