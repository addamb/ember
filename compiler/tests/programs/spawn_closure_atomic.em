// spawn_closure_atomic.em — four worker closures concurrently
// bumping a shared var via `atomic_add(&counter, 1)`. Exercises
// (a) closure capture of a `var` (ref-captured + heap-hoisted),
// (b) N-arg spawn — the inner bump_by takes a count arg which
// the spawn passes through the runtime spawn_closure_1 variant,
// (c) atomic refcounts on the shared closure across threads,
// (d) atomic_add race-free increment on the shared counter box.
//
// Each worker bumps 100 times; four workers → counter = 400.

fn bump_loop(c: inout Int, n: Int) {
    if n == 0 {
        ()
    } else {
        atomic_add(&c, 1)
        bump_loop(&c, n - 1)
    }
}

fn main() -> Int {
    var counter = 0
    let bump = { count: Int in
        bump_loop(&counter, count)
        0
    }
    let n = nursery_new()
    let t1 = spawn bump(100)
    let t2 = spawn bump(100)
    let t3 = spawn bump(100)
    let t4 = spawn bump(100)
    nursery_add(n, t1)
    nursery_add(n, t2)
    nursery_add(n, t3)
    nursery_add(n, t4)
    nursery_join(n)
    println_int(counter)
    0
}
