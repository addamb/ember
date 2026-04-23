// spawn_closure.em — spawning closures into a nursery.
//
// Each iteration creates a closure that captures a per-worker
// integer and spawns it. The nursery joins all workers before
// main exits, so every closure prints exactly once.
//
// Expected output: four lines printing 101..104 (in any order),
// followed by 999.

fn fan_out(n: Nursery, count: Int) {
    if count == 0 {
        ()
    } else {
        let tag = 100 + count
        let worker = { () in
            println_int(tag)
            0
        }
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
