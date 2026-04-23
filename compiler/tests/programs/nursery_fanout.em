// nursery_fanout.em — structured concurrency via explicit Nursery.
//
// Fans out N worker tasks, collects them in a Nursery, joins all
// at once. The key property: after nursery_join returns, ALL
// workers have finished. No forgotten task handles; no race
// between main exiting and a worker still running.
//
// Expected output: "42" printed 4 times (any order), then 999.

fn worker() {
    println_int(42)
}

fn fan_out(n: Nursery, count: Int) {
    if count == 0 {
        ()
    } else {
        let t = spawn worker
        nursery_add(n, t)
        fan_out(n, count - 1)
    }
}

fn main() -> Int {
    let n = nursery_new()
    fan_out(n, 4)
    nursery_join(n)
    println_int(999)
    0
}
